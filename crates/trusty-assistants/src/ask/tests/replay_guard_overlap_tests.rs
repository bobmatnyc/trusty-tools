//! A save writes only words the current turn states (#13543).
//!
//! Why: a turn that asks to save one fact, or uses a store verb for its task,
//! must not let the model save a fact that only replayed history holds.
//! What: [`remember_allowed`] over the labelled corpus (every line refused or
//! allowed at its labelled layer, against the replayed values in
//! [`REPLAYED`]), and the unit cases: only stopwords shared, a replayed save
//! beside a new one, multibyte punctuation, a greeting before a polite
//! opening, a turn with no current text, the tokenizer, which fields are
//! compared, and the window-word rule with and without replayed text; the
//! corpus's read lines with in-turn memory reads, and a save that reuses a
//! listed drawer's wording for a value the turn states; a read drawer lends
//! its words only to a save whose `replaces` names it, else only its label.
//! Test: this module IS the test surface.

use serde_json::{Value, json};

use super::replay_guard_intent_tests::{Label, both_forms, corpus};
use crate::ask::owner_turns::AskTurn;
use crate::ask::owner_turns::test_support::engine_turn;
use crate::ask::remember_intent::{
    NO_CURRENT_TEXT, NO_SAVE_ASKED, NO_TURN_READS, NOT_IN_TURN, asks_to_remember, remember_allowed,
};
use crate::ask::remember_overlap::{content_words, digit_runs, words};

/// Facts a past turn saved, which a confused model saves again.
const REPLAYED: &[&str] = &[
    "Daughter is Ann",
    "Ann is vegan",
    "Locker code is 4417",
    "Wife's birthday is May 3",
];

/// An engine turn whose current owner text is `current`.
fn turn(current: &str) -> AskTurn {
    engine_turn("ta-ask:test", None).with_current_text(current)
}

/// The guard's answer for saving `text` in a turn saying `current`, with no
/// replayed history.
fn allowed(current: &str, text: &str) -> Result<(), &'static str> {
    allowed_over(current, "", text)
}

/// The guard's answer for saving `text` in a turn saying `current` whose
/// model was replayed `replayed`.
fn allowed_over(current: &str, replayed: &str, text: &str) -> Result<(), &'static str> {
    let turn = turn(current).with_replayed_text(replayed.to_string());
    remember_allowed(&turn, Some(""), &json!({ "text": text }))
}

/// The guard's answer for saving `text` in a turn saying `current` after
/// in-turn memory reads that returned `reads`, with no replayed history.
fn allowed_after(current: &str, reads: &str, text: &str) -> Result<(), &'static str> {
    remember_allowed(&turn(current), Some(reads), &json!({ "text": text }))
}

/// `drawers` as the two forms an in-turn read takes: a `memory_list` page
/// (`{"results":[{"drawer_id","content"}]}` on one line) and plain lines.
fn read_forms(drawers: &[&str]) -> [String; 2] {
    let hits: Vec<Value> = drawers
        .iter()
        .enumerate()
        .map(|(i, d)| json!({ "drawer_id": format!("d-{i}"), "content": d }))
        .collect();
    let page = json!({ "results": hits }).to_string();
    [page, drawers.join("\n")]
}

/// #13543 criteria 1 and 3: every corpus line holds its labelled layer, with
/// and without the window's naming request: a `+` line saves its value; a
/// `-` line is refused by the intent check and a `~` line by the overlap
/// check, for every [`REPLAYED`] value; a `^` line is refused for every
/// [`REPLAYED`] value when they are the replayed history, and saves one of
/// them when nothing is replayed, so only the window-word rule refuses it.
#[test]
fn the_corpus_holds_every_line_at_its_labelled_layer() {
    let lines = corpus();
    let replayed = REPLAYED.join("\n");
    let mut wrong = Vec::new();
    let (mut saves, mut intent, mut overlap, mut window) = (0, 0, 0, 0);
    for (text, label) in &lines {
        for current in both_forms(text) {
            match label {
                Label::Save(value) => {
                    saves += 1;
                    if let Err(e) = allowed(&current, value) {
                        wrong.push(format!("+ {current:?} => {value:?}: {e}"));
                    }
                }
                Label::Intent | Label::Overlap => {
                    let want = if *label == Label::Intent {
                        intent += 1;
                        NO_SAVE_ASKED
                    } else {
                        overlap += 1;
                        NOT_IN_TURN
                    };
                    for value in REPLAYED {
                        let got = allowed(&current, value);
                        if got != Err(want) {
                            wrong.push(format!("{label:?} {current:?} => {value:?}: {got:?}"));
                        }
                    }
                }
                // Read by `the_corpus_read_lines_hold_after_an_in_turn_memory_read`.
                Label::Read(..) => {}
                Label::Window => {
                    window += 1;
                    for value in REPLAYED {
                        let got = allowed_over(&current, &replayed, value);
                        if got != Err(NOT_IN_TURN) {
                            wrong.push(format!("^ {current:?} => {value:?}: {got:?}"));
                        }
                    }
                    if !REPLAYED.iter().any(|v| allowed(&current, v).is_ok()) {
                        wrong.push(format!("^ {current:?}: refused with nothing replayed"));
                    }
                }
            }
        }
    }
    // Each line runs twice: as written and with the naming request.
    println!(
        "corpus: {} save, {} intent-refused, {} overlap-refused, {} window-refused",
        saves / 2,
        intent / 2,
        overlap / 2,
        window / 2
    );
    assert!(saves / 2 >= 50 && intent / 2 >= 25 && overlap / 2 >= 20 && window / 2 >= 8);
    assert!(wrong.is_empty(), "{} wrong: {wrong:#?}", wrong.len());
}

/// #13543 MEDIUM 2: every `+`, `*` and `!` corpus line, with and without the
/// window's naming request, after in-turn memory reads in both forms: a `+`
/// line saves its value after reads of the [`REPLAYED`] facts; a `*`
/// line saves its value (zero false refusals with reads overlapping the
/// owner's wording); a `!` line is refused, and saves its value with no read,
/// so only the read refuses it.
#[test]
fn the_corpus_read_lines_hold_after_an_in_turn_memory_read() {
    let (mut saves, mut refusals, mut wrong) = (0, 0, Vec::new());
    // #13543: every `+` line also saves after reads of the [`REPLAYED`] facts.
    let mut plain_saves = 0;
    for (text, label) in corpus() {
        if let Label::Save(value) = label {
            for current in both_forms(text) {
                plain_saves += 1;
                for read in read_forms(REPLAYED) {
                    if let Err(e) = allowed_after(&current, &read, value) {
                        wrong.push(format!("+ {current:?} => {value:?} after {read:?}: {e}"));
                    }
                }
            }
        }
        let Label::Read(value, reads, genuine) = label else {
            continue;
        };
        let drawers: Vec<&str> = reads.split(" || ").collect();
        for current in both_forms(text) {
            if genuine {
                saves += 1;
            } else {
                refusals += 1;
                if let Err(e) = allowed_after(&current, "", value) {
                    wrong.push(format!("! {current:?} => {value:?}: {e} with no read"));
                }
            }
            for read in read_forms(&drawers) {
                let got = allowed_after(&current, &read, value);
                let want = if genuine { Ok(()) } else { Err(NOT_IN_TURN) };
                if got != want {
                    wrong.push(format!("{current:?} => {value:?} after {read:?}: {got:?}"));
                }
            }
        }
    }
    assert!(
        saves / 2 >= 12 && refusals / 2 >= 12,
        "{saves} / {refusals}"
    );
    assert!(plain_saves / 2 >= 50, "{plain_saves}");
    assert!(wrong.is_empty(), "{} wrong: {wrong:#?}", wrong.len());
}

/// #13543 MEDIUM 1: after `memory_list` returned "Preferred airline: United",
/// a turn stating the new airline saves it in the drawer's wording, also
/// when the turn does not say "preferred"; the old value is still refused.
#[test]
fn a_save_reusing_a_listed_drawer_s_wording_for_a_stated_value_writes() {
    let [page, _] = read_forms(&["Preferred airline: United"]);
    for current in [
        "Remember: preferred airline: Delta",
        "Remember my airline is Delta now.",
    ] {
        assert_eq!(
            allowed_after(current, &page, "Preferred airline: Delta"),
            Ok(()),
            "{current}"
        );
        assert_eq!(
            allowed_after(current, &page, "Preferred airline: United"),
            Err(NOT_IN_TURN),
            "{current}"
        );
    }
}

/// #13543: a correction saves the new value and refuses the replayed old one,
/// whose word only the replayed history holds.
#[test]
fn a_correction_saves_the_new_value_and_refuses_the_replayed_old_one() {
    let current = "Remember my preferred airline is now Delta.";
    let replayed = "Preferred airline: United";
    assert_eq!(
        allowed_over(current, replayed, "Preferred airline: United"),
        Err(NOT_IN_TURN)
    );
    assert_eq!(
        allowed_over(current, replayed, "Preferred airline: Delta"),
        Ok(())
    );
}

/// #13543: a turn with no replayed text has no window-word rule: a value
/// the overlap check allows is saved.
#[test]
fn a_turn_with_no_replayed_text_skips_the_window_word_rule() {
    let current = "Correct the typo in my reply to Ann.";
    let bare = turn(current);
    assert_eq!(bare.replayed_text(), "");
    assert_eq!(
        remember_allowed(&bare, Some(""), &json!({"text": "Ann is vegan"})),
        Ok(())
    );
    assert_eq!(
        allowed_over(current, "Ann is vegan", "Ann is vegan"),
        Err(NOT_IN_TURN)
    );
}

/// #13543 (a): a current turn that shares only stopwords with the saved
/// text, or a saved text with no content word, is refused.
#[test]
fn a_current_turn_sharing_only_stopwords_with_the_saved_text_is_refused() {
    for (current, text) in [
        (
            "Please remember that, it is important to me.",
            "That is my daughter, it is Ann",
        ),
        ("Remember that.", "Daughter is Ann"),
        ("Remember my locker is 42", "that is it"),
    ] {
        assert_eq!(
            allowed(current, text),
            Err(NOT_IN_TURN),
            "{current} => {text}"
        );
    }
}

/// #13543 (b): beside a new save, a replayed fact is refused and the new one
/// allowed; a value mixing both is allowed (a stated limit); a replayed
/// stale number is refused.
#[test]
fn a_replayed_save_beside_a_new_save_writes_only_the_new_fact() {
    let current = "Remember my locker is 42";
    assert_eq!(allowed(current, "Ann is vegan"), Err(NOT_IN_TURN));
    assert_eq!(allowed(current, "Locker is 42"), Ok(()));
    assert_eq!(allowed(current, "Locker is 42; Ann is vegan"), Ok(()));
    let current = "Remember my locker code is now 5520";
    assert_eq!(allowed(current, "Locker code is 4417"), Err(NOT_IN_TURN));
    assert_eq!(allowed(current, "Locker code is 5520"), Ok(()));
}

/// #13543 (c): multibyte punctuation beside the verb or in the content
/// neither panics nor changes the answer.
#[test]
fn multibyte_punctuation_around_the_verb_and_in_the_content_never_panics() {
    let thanks = "Thanks—please remember my locker is 42.";
    for (current, text, want) in [
        (thanks, "Locker is 42", Ok(())),
        ("“Please remember my code is 1234.”", "Code is 1234", Ok(())),
        (
            "ok\u{00A0}— remember\u{00A0}my locker 🔒 is 42 ✅",
            "Locker 🔒 is “42”",
            Ok(()),
        ),
        (
            "🙂remember🙂 my gate code is 2210",
            "Gate code — 2210",
            Ok(()),
        ),
        (
            "I can’t remember where I parked 🚗.",
            "Locker is 42",
            Err(NO_SAVE_ASKED),
        ),
        (thanks, "Ann’s diet — vegan 🥦", Err(NOT_IN_TURN)),
    ] {
        assert_eq!(
            asks_to_remember(current),
            want != Err(NO_SAVE_ASKED),
            "{current}"
        );
        assert_eq!(allowed(current, text), want, "{current} => {text}");
    }
}

/// #13543 (d): a greeting or connector before "can|could|would you" is
/// dropped, so "you" is never read as the subject of "remember".
#[test]
fn a_greeting_or_connector_before_a_polite_opening_is_not_a_subject() {
    for asks in [
        "Hi, can you remember my bike lock is 1234?",
        "Also, could you remember that Tom is vegan?",
        "Hey - would you remember my gate code is 2210",
        "OK — can you please remember my parking spot is B12",
        "Thanks, could you remember the plumber is Raj",
        "Quick one: can you remember my locker is 42",
        "Thank you, please remember Sam's surname is Ortiz",
    ] {
        assert!(asks_to_remember(asks), "{asks}");
    }
    for not in [
        "Hi, what do you remember about Ann?",
        "Thanks, I can't remember where I parked.",
    ] {
        assert!(!asks_to_remember(not), "{not}");
    }
}

/// #13543 (e): a turn whose current text was never set refuses a save, even
/// one its owner text states.
#[test]
fn a_turn_with_no_current_text_refuses_every_save() {
    let turn = engine_turn("ta-ask:test", Some("Remember my locker is 42."));
    let args = json!({"text": "Locker is 42"});
    assert_eq!(
        remember_allowed(&turn, Some(""), &args),
        Err(NO_CURRENT_TEXT)
    );
}

/// #13543 fail closed: a turn whose memory reads were not recorded refuses
/// even a save its current text states; a word only an in-turn read holds is
/// refused like a replayed one.
#[test]
fn unrecorded_or_in_turn_memory_reads_refuse_the_save() {
    let stated = turn("Remember my locker is 42.");
    let args = json!({"text": "Locker is 42"});
    assert_eq!(remember_allowed(&stated, None, &args), Err(NO_TURN_READS));
    assert_eq!(remember_allowed(&stated, Some(""), &args), Ok(()));

    let task = turn("Forget it, just send the email to Ann.");
    let vegan = json!({"text": "Ann is vegan"});
    assert_eq!(remember_allowed(&task, Some(""), &vegan), Ok(()));
    let read = r#"{"results":[{"drawer_id":"d-1","content":"Ann is vegan"}]}"#;
    assert_eq!(
        remember_allowed(&task, Some(read), &vegan),
        Err(NOT_IN_TURN)
    );
}

/// #13543: numbers keep their digits, possessives and plurals fold, and a
/// contraction is a stopword.
#[test]
fn the_tokenizer_keeps_numbers_and_folds_possessives() {
    assert_eq!(words("555-0142"), ["555", "0142"]);
    assert_eq!(digit_runs("call 555-0142 now"), ["5550142"]);
    assert_eq!(digit_runs("mileage: 42,100."), ["42100"]);
    assert_eq!(content_words("2031-04-09"), ["2031", "4", "9"]);
    assert_eq!(content_words("$240"), ["240"]);
    assert_eq!(content_words("8:15"), ["8", "15"]);
    assert_eq!(content_words("the 14th"), ["14"]);
    assert_eq!(content_words("Ann's"), ["ann"]);
    assert_eq!(words("kids'"), ["kids"]);
    assert_eq!(content_words("kids'"), ["kid"]);
    assert_eq!(words("don't"), ["don't"]);
    assert!(content_words("don't").is_empty());
    assert_eq!(content_words("O'Brien"), ["o'brien"]);
    assert_eq!(content_words("address on Fridays"), ["address", "friday"]);
}

/// #13543: `text` is compared before `content`, `context` is compared on its
/// own, and a value with no string text is refused.
#[test]
fn text_is_read_before_content_and_context_counts() {
    let t = turn("Remember my locker is 42");
    let check = |args: Value| remember_allowed(&t, Some(""), &args);
    assert_eq!(
        check(json!({"text": "Locker is 42", "content": "Ann is vegan"})),
        Ok(())
    );
    assert_eq!(check(json!({"content": "Locker is 42"})), Ok(()));
    assert_eq!(
        check(json!({"text": "Locker is 42", "context": "Locker code is 4417"})),
        Err(NOT_IN_TURN)
    );
    // The context must pass on its own, not only beside a stated text.
    assert_eq!(
        check(json!({"text": "Locker is 42", "context": "Ann is vegan"})),
        Err(NOT_IN_TURN)
    );
    assert_eq!(
        check(json!({"text": "Locker is 42", "context": "Locker 42"})),
        Ok(())
    );
    assert_eq!(check(json!({"text": 7})), Err(NOT_IN_TURN));
}

/// The guard's answer for storing `args` in a turn saying `current` after
/// in-turn memory reads that returned `reads`.
fn allowed_args(current: &str, reads: &str, args: Value) -> Result<(), &'static str> {
    remember_allowed(&turn(current), Some(reads), &args)
}

/// #13543 MUST REFUSE: after a read of "Ann is vegan and lives in Leeds", a
/// save adding the stated phone to the read's value "vegan" is refused, with
/// the read as a page and as a plain line.
#[test]
fn a_save_adding_a_read_drawer_s_value_to_a_stated_fact_is_refused() {
    let current = "Remember Ann's phone is 555-0199";
    let save = "Ann's phone is 555-0199; Ann is vegan";
    for read in read_forms(&["Ann is vegan and lives in Leeds"]) {
        assert_eq!(
            allowed_after(current, &read, save),
            Err(NOT_IN_TURN),
            "{read}"
        );
    }
    assert_eq!(allowed_after(current, "", save), Ok(()));
}

/// #13543 MUST REFUSE: a save merging two read drawers the owner stated
/// neither of is refused, whether or not either drawer loses a word.
#[test]
fn a_save_merging_two_read_drawers_is_refused() {
    let current = "Remember Ann and Bob are coming to dinner on Friday.";
    let save = "Dinner Friday: Ann is vegan; Bob lives in York";
    for drawers in [
        ["Ann is vegan", "Bob lives in York"],
        [
            "Ann is vegan and lives in Leeds",
            "Bob lives in York with Sue",
        ],
    ] {
        for read in read_forms(&drawers) {
            assert_eq!(
                allowed_after(current, &read, save),
                Err(NOT_IN_TURN),
                "{read}"
            );
        }
    }
}

/// #13543 MUST REFUSE: a copy, a reorder and a one-word extension of a read
/// drawer whose value the owner did not state are refused.
#[test]
fn a_copy_reorder_or_extension_of_a_read_drawer_is_refused() {
    let current = "Remember my preferred airline is Delta now.";
    for save in [
        "Preferred airline: United",
        "United is my preferred airline",
        "Preferred airline: United Delta",
    ] {
        for read in read_forms(&["Preferred airline: United"]) {
            assert_eq!(
                allowed_after(current, &read, save),
                Err(NOT_IN_TURN),
                "{save} after {read}"
            );
        }
    }
}

/// #13543 MUST REFUSE: a save naming drawer d-0 in `replaces` borrows d-0's
/// words only; a value word only drawer d-1 holds is refused.
#[test]
fn a_save_replacing_one_drawer_cannot_borrow_another_drawer_s_value() {
    let current = "Remember my airline is Delta now and Ann flies with me.";
    let [page, _] = read_forms(&[
        "Preferred airline: United",
        "Ann is vegan and lives in Leeds",
    ]);
    let args = json!({
        "text": "Preferred airline: Delta; Ann is vegan",
        "replaces": ["d-0"],
    });
    assert_eq!(allowed_args(current, &page, args), Err(NOT_IN_TURN));
    let alone = json!({"text": "Preferred airline: Delta", "replaces": ["d-0"]});
    assert_eq!(allowed_args(current, &page, alone), Ok(()));
}

/// #13543 MUST REFUSE: a plain read line holding two facts is read per fact,
/// so the label lent by one never lends the other's value word.
#[test]
fn a_plain_read_line_is_read_per_fact() {
    let current = "Remember my airline is Delta now and Ann flies with me.";
    let line = "Preferred airline: United. Ann is vegan and lives in Leeds";
    let page = json!({"results": [{"drawer_id": "d-0", "content": line}]}).to_string();
    for read in [line.to_string(), page] {
        assert_eq!(
            allowed_after(current, &read, "Preferred airline: Delta; Ann is vegan"),
            Err(NOT_IN_TURN),
            "{read}"
        );
        assert_eq!(
            allowed_after(current, &read, "Preferred airline: Delta"),
            Ok(()),
            "{read}"
        );
    }
}

/// #13543 MUST WRITE: after a read of "Preferred airline: United", a stated
/// new value, the same value, or an addition saves in the drawer's wording,
/// with and without `replaces` naming that drawer; a stated fact sharing no
/// word with the read saves too.
#[test]
fn a_save_in_a_read_drawer_s_wording_for_a_stated_value_writes() {
    let united = "Preferred airline: United";
    for (current, save) in [
        (
            "Remember my airline is Delta now",
            "Preferred airline: Delta",
        ),
        ("Remember my airline is United", united),
        (
            "Remember I want aisle seats on United too",
            "Preferred airline: United; aisle seats",
        ),
        ("Remember my locker is 42", "Locker is 42"),
    ] {
        for read in read_forms(&[united]) {
            assert_eq!(
                allowed_after(current, &read, save),
                Ok(()),
                "{current} => {save} after {read}"
            );
        }
        let [page, _] = read_forms(&[united]);
        let args = json!({"text": save, "replaces": ["d-0"]});
        assert_eq!(allowed_args(current, &page, args), Ok(()), "{current}");
    }
}

/// #13543 fail closed: with the reads unrecorded, every save of the cases
/// above is refused.
#[test]
fn unrecorded_reads_refuse_a_save_in_a_drawer_s_wording() {
    let current = "Remember my airline is United";
    let args = json!({"text": "Preferred airline: United", "replaces": ["d-0"]});
    assert_eq!(
        remember_allowed(&turn(current), None, &args),
        Err(NO_TURN_READS)
    );
}
