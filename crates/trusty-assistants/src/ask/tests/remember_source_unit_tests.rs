//! Unit tests of the remember source helpers (#13543).
//!
//! Why: the engine-level tests in `remember_source_tests` drive whole asks;
//! the fold, the region stripper, the label shapes and the schema edit have
//! edges (multibyte text, lone quotes, word edges) a whole ask hides.
//! What: each test calls one helper directly with a table of inputs.
//! Test: this module IS the test surface.

use serde_json::json;

use crate::ask::memory_write::quote_only;
use crate::ask::remember_labels::check_labels;
use crate::ask::remember_source::{fold, quoted_from_owner, strip_data};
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
