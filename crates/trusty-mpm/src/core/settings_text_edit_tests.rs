//! Tests for the #12077 order-preserving member removal.

use serde_json::json;

use super::*;

/// #12077 (e): a removed top-level member goes from any position and every
/// other byte, the final newline or its absence included, stays.
#[test]
fn a_top_level_member_goes_and_every_other_byte_stays_12077() {
    let cases = [
        (
            "{\n  \"z\": 1,\n  \"gone\": {\"a\": [1, \"}\"]},\n  \"a\": 2\n}\n",
            "{\n  \"z\": 1,\n  \"a\": 2\n}\n",
        ),
        ("{\"gone\": true, \"z\": 1}", "{\"z\": 1}"),
        ("{\"z\": 1,\"gone\":\"x\\\"y\"}\n", "{\"z\": 1}\n"),
        ("\n{ \"gone\": null }\n", "\n{}\n"),
    ];
    for (text, expected) in cases {
        let mut want: Value = serde_json::from_str(text).expect("json");
        want.as_object_mut().expect("object").remove("gone");
        assert_eq!(
            rewrite_to(text, &want).expect("rewrite"),
            expected,
            "{text}"
        );
    }
}

/// #12077 (e): a nested member goes, and an object emptied by the change goes
/// as a whole when the wanted value drops it.
#[test]
fn a_nested_member_and_an_emptied_object_go_12077() {
    let text = "{\"z\": 1, \"s\": {\"b\": \"off\", \"a\": \"off\"}, \"t\": {\"x\": 1}}";
    let want = json!({"z": 1, "s": {"a": "off"}});
    assert_eq!(
        rewrite_to(text, &want).expect("rewrite"),
        "{\"z\": 1, \"s\": {\"a\": \"off\"}}"
    );
}

/// #12077: anything other than a removal is refused, so no caller writes it.
#[test]
fn a_change_that_is_not_a_removal_is_refused_12077() {
    let text = "{\"z\": 1, \"l\": [1, 2]}";
    for want in [
        json!({"z": 2, "l": [1, 2]}),
        json!({"z": 1, "l": [1]}),
        json!({"z": 1, "l": [1, 2], "new": true}),
    ] {
        assert!(rewrite_to(text, &want).is_err(), "{want}");
    }
    assert!(rewrite_to("{ not json", &json!({})).is_err());
}

/// #12077: a file whose text and value disagree (a duplicate key) is refused.
#[test]
fn duplicate_keys_are_refused_12077() {
    let text = "{\"gone\": 1, \"z\": 1, \"gone\": 2}";
    assert!(rewrite_to(text, &json!({"z": 1})).is_err());
}
