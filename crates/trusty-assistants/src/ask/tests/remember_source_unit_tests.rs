//! Unit tests of the remember source helpers (#13543).
//!
//! Why: the engine-level tests in `remember_source_tests` drive whole asks;
//! the fold, the region stripper, the label shapes and the schema edit have
//! edges (multibyte text, lone quotes, word edges) a whole ask hides.
//! What: each test calls one helper directly with a table of inputs.
//! Test: this module IS the test surface.

use std::io::Write;

use serde_json::json;

use super::memory_write_tests::home;
use crate::ask::live_state::ToolCallRecord;
use crate::ask::memory_write::quote_only;
use crate::ask::owner_turns::test_support::{engine_turn, log_owner_turn};
use crate::ask::remember_labels::{check_labels, check_replaces};
use crate::ask::remember_source::{check, fold, pending_save, quoted_from_owner, strip_data};
use crate::ask::turn_log::TURN_LOG_FILE;
use crate::assistants::home::STORES_DIR;
use crate::handoff::architect::ask_thread_id;
use crate::tools::assistant_memory::own_palace_schema;

/// The fold lower-cases, makes curly quotes and dashes ASCII, collapses every
/// whitespace run (a no-break space too) and leaves multibyte text whole.
#[test]
fn fold_makes_typography_ascii_and_keeps_multibyte_text() {
    let folded = fold("  Ann\u{00A0}IS\n\t\u{201C}Vegan\u{201D} \u{2014} Zo\u{00EB}  ");
    assert_eq!(folded, "ann is \"vegan\" - zo\u{00EB}");
    assert_eq!(fold("It\u{2019}s"), "it's");
    assert_eq!(fold("   "), "");
}

/// Quoted, fenced and `>` regions go; apostrophes and a lone inch mark stay.
#[test]
fn strip_data_hides_each_wrapper_and_keeps_apostrophes() {
    let quoted = strip_data("say \"hi\" now");
    assert!(
        quoted.contains('\u{FFFC}') && !quoted.contains("hi"),
        "{quoted:?}"
    );
    assert_eq!(strip_data("don't 'quote' me"), "don't 'quote' me\n");
    assert_eq!(strip_data("a 5\" screen"), "a 5\" screen\n");
    let blocks = strip_data("a\n> b\n```\nc\n```\nd");
    assert!(!blocks.contains('b') && !blocks.contains('c'), "{blocks:?}");
    assert!(
        blocks.starts_with("a\n") && blocks.ends_with("d\n"),
        "{blocks:?}"
    );
    let curly = strip_data("x \u{201C}secret\u{201D} y");
    assert!(!curly.contains("secret"), "{curly:?}");
}

/// A span must hold a word, sit on word edges, and not follow a negator;
/// multibyte text neither panics nor mismatches.
#[test]
fn quoted_from_owner_holds_word_edges_negation_and_multibyte_text() {
    let ok = [
        ("Remember my locker is 42.", "my locker is 42"),
        ("Remember my locker is 42.", "MY  LOCKER\u{00A0}IS 42"),
        (
            "Thanks\u{2014}please remember my locker is 42. \u{1F642}",
            "my locker is 42",
        ),
        (
            "\u{8BF7}\u{8BB0}\u{4F4F} \u{6211}\u{7684}\u{67DC}42",
            "\u{6211}\u{7684}\u{67DC}42",
        ),
        ("Don't forget my locker is 42.", "my locker is 42"),
        ("Never forget my locker is 42.", "my locker is 42"),
        ("Ann is vegan, not Bea.", "Ann is vegan"),
    ];
    for (owner, text) in ok {
        assert_eq!(quoted_from_owner(owner, text), Ok(()), "{owner} / {text}");
    }
    let refused = [
        ("Remember Ann is vegan.", "..."),
        ("Remember Ann is vegan.", "veg"),
        ("Remember Anna is vegan.", "Ann"),
        ("Ann is not vegan.", "vegan"),
        ("Ann is really not very vegan.", "vegan"),
        ("Ann can't eat dairy.", "eat dairy"),
        ("Remember Ann is vegan.", "Ann is vegan and lives in Leeds"),
    ];
    for (owner, text) in refused {
        assert!(quoted_from_owner(owner, text).is_err(), "{owner} / {text}");
    }
}

/// A negator that belongs to "forget" asks to keep the fact; a "forget" with
/// no such negator, or a negated save verb, asks for no save.
// #13543: the word window read "don't let me forget X" as "not X".
#[test]
fn a_negated_forget_asks_to_keep_and_a_plain_forget_does_not() {
    let fact = "my locker is 42";
    for lead in [
        "Don't let me forget",
        "Please don\u{2019}t let me forget that",
        "I don't want to forget",
        "I do not want to ever forget that",
        "I don't want you to forget",
        "Don't ever forget",
        "I can't afford to forget",
        "I always forget that",
        "Try not to forget",
        "I would hate to forget that",
        "I tend to forget",
        "It's easy to forget that",
        "Sorry can't talk don't forget",
        "Forget it and save",
    ] {
        let owner = format!("{lead} {fact}.");
        assert_eq!(quoted_from_owner(&owner, fact), Ok(()), "{owner}");
    }
    for lead in [
        "Do not remember",
        "Don't save",
        "Forget",
        "Please forget that",
        "I want you to forget",
        "You need to forget",
        "Can't you forget",
        "No need to remember",
        "I don't want you to remember",
        "Don't let me remember",
    ] {
        let owner = format!("{lead} {fact}.");
        assert!(quoted_from_owner(&owner, fact).is_err(), "{owner}");
    }
    for owner in ["I'm not vegan.", "Don't let me forget I'm not vegan."] {
        assert!(quoted_from_owner(owner, "vegan").is_err(), "{owner}");
    }
}

/// A withheld save or a forget that ends in a colon covers the text after it,
/// on the next line, in quotes or further on in the sentence too.
// #13543: the colon ended the search for a negator.
#[test]
fn a_withheld_save_or_a_forget_before_a_colon_saves_nothing() {
    let fact = "my locker is 42";
    for lead in [
        "Forget this:",
        "Forget:",
        "Please forget the following:",
        "Don't save:",
        "Don\u{2019}t save this, please:",
        "Do not remember this:",
        "Never save this:",
        "Don't note this down:",
        "I don't want you to remember this:",
        "Don't save this: my gym is on Elm St, and",
        "Don't save this: locker:",
    ] {
        for owner in [
            format!("{lead} {fact}."),
            format!("{lead}\n{fact}"),
            format!("{lead} \"{fact}\""),
            format!("{lead}\n> {fact}"),
            format!("Hi. {lead} {fact}."),
        ] {
            assert!(quoted_from_owner(&owner, fact).is_err(), "{owner}");
        }
    }
    for lead in [
        "Remember this:",
        "Don't forget:",
        "Don't let me forget this:",
        "Note:",
        "Correction:",
        "I'm not sure I said this. Remember:",
        "Don't save the old one. Remember this:",
        "Forget it: remember",
        "Don't save this: my gym is on Elm St, but remember",
        "I can't remember if I told you:",
        "That's not right:",
    ] {
        for owner in [format!("{lead} {fact}."), format!("{lead}\n{fact}")] {
            assert_eq!(quoted_from_owner(&owner, fact), Ok(()), "{owner}");
        }
    }
}

/// A refusal that points at the fact from the sentence or clause beside it, or
/// before a spaced dash, refuses the save.
// #13543: only the words before the fact in its own clause were read.
#[test]
fn a_refusal_that_points_at_the_fact_from_beside_it_saves_nothing() {
    let fact = "my locker is 42";
    for owner in [
        "Don't save this. My locker is 42.",
        "Forget this. My locker is 42.",
        "Please don\u{2019}t save this to memory. My locker is 42.",
        "My gym is on Elm St. Forget this. My locker is 42.",
        "Don't save this, my locker is 42.",
        "My locker is 42. Don't save that.",
        "My locker is 42. Forget it.",
        "My locker is 42. No, please forget about it.",
        "My locker is 42. Do not save this.",
        "My locker is 42. I don't want you to remember it.",
        "My locker is 42, but don't remember it.",
        "My locker is 42 at the gym, but never save that!",
        "My locker is 42\ndon't save that",
        "My locker is 42 - don't save that.",
        "Remember my locker is 42. Actually, forget it.",
        "My locker is 42. Don't save that. Remember this: my gym is on Elm St.",
        "Don't save this - my locker is 42.",
        "Don't save this \u{2013} my locker is 42.",
        "Forget this \u{2014} my locker is 42.",
    ] {
        assert!(quoted_from_owner(owner, fact).is_err(), "{owner}");
    }
}

/// A refusal covers only what it points at, and a save request of the fact's
/// own, or one that points at it later, wins.
#[test]
fn a_refusal_beside_the_fact_reaches_no_further_than_it_points() {
    let fact = "my locker is 42";
    for owner in [
        "Forget it. Remember my locker is 42.",
        "Forget this, remember my locker is 42.",
        "Don't save that. Remember my locker is 42 instead.",
        "Don't save that. My locker is 42.",
        "Don't save this. My gym is on Elm St. My locker is 42.",
        "Don't save this file. My locker is 42.",
        "I don't remember it. Remember my locker is 42.",
        "My locker is 42. I can never remember it.",
        "My locker is 42. Ann can't remember it.",
        "My locker is 42. Don't forget it.",
        "Remember my locker is 42. Don't forget that.",
        "Remember my locker is 42. Don't save my gym is on Elm St.",
        "Remember my locker is 42. Don't save this: my gym is on Elm St.",
        "Remember my locker is 42. Don't save this. My gym is on Elm St.",
        "Remember my locker is 42. My gym is on Elm St. Don't save that.",
        "My locker is 42. Don't save that. Actually, remember it.",
        "Don't save this. My locker is 42. No, do remember it.",
        "My locker is 42. Don't save that. Remember my locker is 42.",
        "Remember this - my locker is 42.",
        "Don't forget \u{2014} my locker is 42.",
        "Forget it - remember my locker is 42.",
    ] {
        assert_eq!(quoted_from_owner(owner, fact), Ok(()), "{owner}");
    }
    let owner = "Remember my locker is 42. Don't save my gym is on Elm St.";
    assert!(quoted_from_owner(owner, "my gym is on Elm St").is_err());
}

/// A quoted value saves when a save cue of the owner's own words stands
/// earlier in its sentence, with or without the words around it.
// #13543: the cue was read in the three words before the quote only.
#[test]
fn a_cue_earlier_in_its_sentence_asks_for_a_quoted_value() {
    let ok = [
        (
            "Remember my wifi password is \"xyz\".",
            "my wifi password is \"xyz\"",
        ),
        ("Remember my wifi password is \"xyz\".", "xyz"),
        (
            "Remember my wifi password is `xyz`",
            "my wifi password is `xyz`",
        ),
        (
            "Hi. Remember my dog is called \"Rex\" and my cat is called \"Tom\".",
            "my cat is called \"Tom\"",
        ),
        (
            "Don't forget my dog is called \"Rex\".",
            "my dog is called \"Rex\"",
        ),
        (
            "Please remember this:\n\"my locker is 42\"",
            "my locker is 42",
        ),
        ("Remember this:\n> my locker is 42", "my locker is 42"),
    ];
    for (owner, text) in ok {
        assert_eq!(quoted_from_owner(owner, text), Ok(()), "{owner} / {text}");
    }
}

/// Quoted data stays data: with no cue before it in its own sentence, with
/// the cue inside the data, under a negated cue or a plain "forget", and in a
/// fence or `>` line no cue leads into.
#[test]
fn a_quote_with_no_cue_of_its_own_sentence_stays_data() {
    let fact = "my locker is 42";
    for owner in [
        // No cue in the owner's own words of that sentence.
        "Ann wrote \"my locker is 42\".",
        "Ann wrote \"my locker is 42\", please remember it.",
        // The cue is inside the data.
        "Ann wrote \"remember my locker is 42\" today.",
        "Ann wrote `remember` and \"my locker is 42\".",
        "Summarize:\n> Remember my locker is 42.",
        "Summarize:\n```\nRemember my locker is 42.\n```",
        // The cue is in another sentence.
        "Remember the milk. Ann wrote \"my locker is 42\".",
        "Please remember. \"my locker is 42\"",
        "Remember the milk\nAnn wrote \"my locker is 42\"",
        // One cue, and a second quote in another sentence.
        "Remember this: \"my dog is Rex\". Ann wrote \"my locker is 42\".",
        "Remember this: \"my dog is Rex.\" Ann wrote \"my locker is 42\".",
        "Remember this: \"my dog is Rex\"\nAnn wrote \"my locker is 42\".",
        "Remember this: \"my dog is Rex\"\n\"my locker is 42\"",
        // No save is asked for.
        "Don't remember this: \"my locker is 42\"",
        "Forget this: \"my locker is 42\"",
        "Update my weekly calendar with \"my locker is 42\"",
        // A fence or `>` line with no cue just before it.
        "Remember my dog is called Rex\n> my locker is 42",
        "Remember my dog is called Rex\n```\nmy locker is 42\n```",
    ] {
        assert!(quoted_from_owner(owner, fact).is_err(), "{owner}");
    }
}

/// Short single-token labels pass; a sentence, an uppercase or malformed slot,
/// too long a part, too many tags and a non-string do not.
#[test]
fn label_shapes_pass_short_tokens_and_refuse_sentences() {
    let ok = json!({
        "fact_key": "person:daughter/name",
        "tags": ["a", "b-c", "d_e", "Gym1", "x"],
        "room": "gym",
    });
    assert_eq!(check_labels(&ok), Ok(()));
    assert_eq!(check_labels(&json!({"text": "no labels"})), Ok(()));
    let long_room = "r".repeat(25);
    let refused = [
        json!({"fact_key": "Person:daughter/name"}),
        json!({"fact_key": "person:daughter"}),
        json!({"fact_key": "a:b/this_aspect_is_far_too_long"}),
        json!({"fact_key": 3}),
        json!({"room": "two words"}),
        json!({"room": long_room}),
        json!({"tags": ["a", "b", "c", "d", "e", "f"]}),
        json!({"tags": ["Ann is vegan"]}),
        json!({"tags": "locker"}),
    ];
    for args in refused {
        assert!(check_labels(&args).is_err(), "{args}");
    }
}

/// Whether `owner` lets a save replace a listed drawer whose text is `row`.
fn may_replace(owner: &str, row: &str) -> bool {
    let rows = json!({"result": {"drawers": [{"drawer_id": "d-1", "content": row}]}});
    let read = ToolCallRecord {
        name: "memory_list".to_string(),
        server: "builtin".to_string(),
        ok: true,
        text: rows.to_string(),
    };
    check_replaces(&json!({"replaces": ["d-1"]}), owner, &[read]).is_ok_and(|stay| stay.is_empty())
}

/// A listed row counts as typed by the owner only as whole words: `tea` in
/// "steak" and `42` in "4.42" name no drawer to delete.
// #13543: the delete path compared a substring.
#[test]
fn a_row_inside_a_longer_word_is_not_typed_by_the_owner() {
    for (owner, row) in [
        ("Remember my steak order is rare.", "tea"),
        ("Remember I like teatime.", "tea"),
        ("Remember my code is 1423.", "42"),
        ("Remember my time was 4.42 minutes.", "42"),
        ("Remember my room is 42-B.", "42"),
        ("Remember my steak order is rare.", ""),
    ] {
        assert!(!may_replace(owner, row), "{owner} / {row}");
    }
    for (owner, row) in [
        ("I said tea. Remember I like coffee.", "tea"),
        ("It was \"42\", remember it is 43.", "42"),
        ("Not steak but tea", "Tea"),
    ] {
        assert!(may_replace(owner, row), "{owner} / {row}");
    }
}

/// One id that may not be removed keeps every listed drawer but the save's own
/// slot, which the store replaces itself; a malformed list is an error.
#[test]
fn one_id_that_may_not_go_keeps_the_whole_replaces_list() {
    let rows = json!({"result": {"drawers": [
        {"drawer_id": "typed", "content": "Locker is 17"},
        {"drawer_id": "other", "content": "Ann is vegan"},
        {"drawer_id": "slot", "content": "Old", "fact_key": "gym:locker/number"},
    ]}});
    let calls = [ToolCallRecord {
        name: "memory_list".to_string(),
        server: "builtin".to_string(),
        ok: true,
        text: rows.to_string(),
    }];
    let owner = "Locker is 17 no more. Remember my locker is 42.";
    let stay = |ids: serde_json::Value| {
        let args = json!({"fact_key": "gym:locker/number", "replaces": ids});
        check_replaces(&args, owner, &calls)
    };
    assert_eq!(stay(json!(["typed", "slot"])), Ok(vec![]));
    assert_eq!(
        stay(json!(["typed", "slot", "other"])),
        Ok(vec!["typed".to_string(), "other".to_string()])
    );
    assert_eq!(stay(json!(["unread"])), Ok(vec!["unread".to_string()]));
    assert!(stay(json!("typed")).is_err() && stay(json!([7])).is_err());
}

/// The save schema the model gets has no `context`, still offers `replaces`,
/// and states the owner's-words rule.
#[test]
fn the_save_schema_has_no_context_and_states_the_quote_rule() {
    let schema = quote_only(own_palace_schema("memory_remember"));
    let properties = &schema["function"]["parameters"]["properties"];
    assert!(properties.get("context").is_none(), "{schema}");
    assert!(properties.get("replaces").is_some(), "{schema}");
    let text = properties["text"]["description"]
        .as_str()
        .unwrap_or_default();
    assert!(text.contains("owner's own words"), "{schema}");
    let tool = schema["function"]["description"]
        .as_str()
        .unwrap_or_default();
    assert!(tool.ends_with("never a sentence."), "{schema}");
}

/// A successful non-memory tool call whose result is a mail holding
/// "my locker is 42", as the engine's call log records it.
fn mail_record() -> ToolCallRecord {
    ToolCallRecord {
        name: "mcp__gworkspace__search_gmail".to_string(),
        server: "gworkspace".to_string(),
        ok: true,
        text: "From: desk@example.com. Hello, my locker is 42.".to_string(),
    }
}

/// #13600, criterion 4: with no owner words to collect for the turn (no
/// current text, no pending save) a save is refused as a restate, though a
/// tool result of the turn holds the fact; with current text that lacks the
/// fact it is refused as unquoted. A pending save whose words lack the fact
/// (an offer built from a tool result) is refused as a restate (#13543).
#[test]
fn a_save_with_no_owner_words_is_refused_whatever_a_tool_returned() {
    let calls = [mail_record()];
    let args = json!({"text": "my locker is 42"});

    let no_words = engine_turn("ta-ask:izzie", None);
    let refused = check(&no_words, None, &calls, &args).expect_err("no owner words");
    assert!(refused.restate, "{refused:?}");

    let summary = engine_turn("ta-ask:izzie", None).with_current_text("Summarize my inbox.");
    let refused = check(&summary, None, &calls, &args).expect_err("tool-only fact");
    assert!(refused.retry_quoted && !refused.restate, "{refused:?}");

    let pending = Some("What did the gym email say?");
    let refused = check(&no_words, pending, &calls, &args).expect_err("tool-only pending");
    assert!(refused.restate && !refused.retry_quoted, "{refused:?}");
}

/// #13600, criterion 4: a turn log that cannot be read leaves a bare yes
/// with no pending save, so the save is refused even though the log held an
/// offer about these words and a tool result holds them. Control: the same
/// log, readable, makes the owner's previous message the pending text.
#[test]
fn an_unreadable_turn_log_leaves_a_yes_nothing_to_save() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "izzie");
    log_owner_turn(
        a.path(),
        None,
        "My locker is 42.",
        "Got it. Shall I remember that your locker is 42?",
    );
    let yes = engine_turn(&ask_thread_id(a.id()), Some("yes"));
    let instance = a.id().as_str();
    assert_eq!(
        pending_save(a.path(), instance, &yes).as_deref(),
        Some("My locker is 42.")
    );

    let log = a.path().join(STORES_DIR).join(TURN_LOG_FILE);
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&log)
        .expect("open the turn log");
    file.write_all(b"not a turn record\n")
        .expect("corrupt the turn log");
    drop(file);

    let pending = pending_save(a.path(), instance, &yes);
    assert_eq!(pending, None);
    let args = json!({"text": "my locker is 42"});
    let refused =
        check(&yes, pending.as_deref(), &[mail_record()], &args).expect_err("fails closed");
    assert!(refused.restate, "{refused:?}");
}
