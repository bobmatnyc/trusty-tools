//! Unit tests for `pages.rs`; expected values come from Python 0.7.0
//! (`pages.validate`, `page_fields.key_allowed`, `page_query.clicked`).

use super::*;

fn parse(text: &str) -> Json {
    Json::parse(text.as_bytes()).unwrap_or_else(|e| panic!("{text}: {e}"))
}

fn outcome(frame: &str) -> String {
    match validate(&parse(frame)) {
        Ok(op) => op.to_owned(),
        Err(r) => r.response().dumps(false).unwrap_or_default(),
    }
}

const BARE: &str = r#"{"ok":false,"error":"InvalidRequest"}"#;
const NAMED: &str = r#"{"ok":false,"error":"InvalidRequest","field":"request_id"}"#;

#[test]
fn validation_refuses_what_python_refuses() {
    let l = r#""lease":"L""#;
    let x200 = "x".repeat(200);
    let x201 = "x".repeat(201);
    let x8193 = "x".repeat(8193);
    let files10 = [r#"{"name":"a","type":"","data":"YQ=="}"#; 10].join(",");
    let cases: Vec<(String, &str)> = vec![
        (r#"{"op":"tabs"}"#.into(), "tabs"),
        (r#"{"op":"tabs","x":1}"#.into(), BARE),
        (r#"{"op":"select","tab":0}"#.into(), "select"),
        (r#"{"op":"select","tab":1.0}"#.into(), BARE),
        (
            format!(r#"{{"op":"page_read",{l},"max_chars":250000}}"#),
            "page_read",
        ),
        (
            format!(r#"{{"op":"page_read",{l},"max_chars":250001}}"#),
            BARE,
        ),
        (
            format!(r#"{{"op":"page_read",{l},"viewport_only":1}}"#),
            BARE,
        ),
        (format!(r#"{{"op":"page_read",{l},"scope_ref":""}}"#), BARE),
        (
            format!(r#"{{"op":"page_find",{l},"text":"{x200}"}}"#),
            "page_find",
        ),
        // #11860: page_find refusals name the field; the rest are in
        // `page_find_takes_role_or_name_alone_and_names_a_bad_argument`.
        (
            format!(r#"{{"op":"page_find",{l},"text":"{x201}"}}"#),
            r#"{"ok":false,"error":"InvalidRequest","field":"text"}"#,
        ),
        (
            format!(r#"{{"op":"page_find",{l},"role":"b","limit":0}}"#),
            r#"{"ok":false,"error":"InvalidRequest","field":"limit"}"#,
        ),
        (
            format!(r#"{{"op":"page_click",{l},"request_id":"r","ref":"e","dialog":"maybe"}}"#),
            BARE,
        ),
        (
            r#"{"op":"page_click","lease":"","request_id":"r","ref":"e"}"#.into(),
            BARE,
        ),
        (
            format!(r#"{{"op":"page_click",{l},"request_id":"","ref":5}}"#),
            NAMED,
        ),
        (format!(r#"{{"op":"page_click",{l},"ref":"e"}}"#), NAMED),
        (
            format!(
                r#"{{"op":"page_scroll",{l},"request_id":"r","to":"element","ref":"e","wait_ms":5000}}"#
            ),
            "page_scroll",
        ),
        (
            format!(
                r#"{{"op":"page_scroll",{l},"request_id":"r","to":"down","ref":"e","wait_ms":0}}"#
            ),
            BARE,
        ),
        (
            format!(
                r#"{{"op":"page_scroll",{l},"request_id":"r","to":"down","ref":null,"wait_ms":true}}"#
            ),
            BARE,
        ),
        (
            format!(
                r#"{{"op":"page_scroll",{l},"request_id":"r","to":"down","ref":null,"wait_ms":5001}}"#
            ),
            BARE,
        ),
        (
            format!(
                r#"{{"op":"page_press",{l},"request_id":"r","ref":"e","key":"é","modifiers":["Meta","Alt"]}}"#
            ),
            "page_press",
        ),
        (
            format!(
                r#"{{"op":"page_press",{l},"request_id":"r","ref":5,"key":"a","modifiers":[]}}"#
            ),
            BARE,
        ),
        (
            format!(
                r#"{{"op":"page_press",{l},"request_id":"r","ref":null,"key":"ab","modifiers":[]}}"#
            ),
            BARE,
        ),
        (
            format!(
                r#"{{"op":"page_press",{l},"request_id":"r","ref":null,"key":"\u200b","modifiers":[]}}"#
            ),
            BARE,
        ),
        (
            format!(r#"{{"op":"page_type",{l},"request_id":"r","ref":"e","text":"{x8193}"}}"#),
            BARE,
        ),
        (
            format!(r#"{{"op":"page_select",{l},"request_id":"r","ref":"e","value":""}}"#),
            "page_select",
        ),
        (
            format!(
                r#"{{"op":"page_upload",{l},"request_id":"r","ref":"e","files":[{{"name":"a/b","type":"","data":""}}]}}"#
            ),
            BARE,
        ),
        (
            format!(r#"{{"op":"page_upload",{l},"request_id":"r","ref":"e","files":[]}}"#),
            BARE,
        ),
        (
            format!(r#"{{"op":"page_upload",{l},"request_id":"r","ref":"e","files":[{files10}]}}"#),
            "page_upload",
        ),
        (
            format!(r#"{{"op":"page_navigate",{l},"request_id":"r","url":""}}"#),
            BARE,
        ),
        (
            format!(r#"{{"op":"page_navigate",{l},"request_id":"r","url":"http://127.0.0.1:1/"}}"#),
            "page_navigate",
        ),
        (
            format!(r#"{{"op":"page_drag",{l},"request_id":"r","ref":"e","target":""}}"#),
            BARE,
        ),
        (format!(r#"{{"op":"release",{l}}}"#), "release"),
        (format!(r#"{{"op":"switch",{l},"request_id":"r"}}"#), BARE),
        (r#"{"op":5}"#.into(), BARE),
        (r#"{"op":"nope"}"#.into(), BARE),
    ];
    for (frame, want) in &cases {
        assert_eq!(outcome(frame), *want, "{}", &frame[..frame.len().min(120)]);
    }
}

// #11860: the MCP server sends every page_find control, so an unused term
// arrives as an explicit null and must not refuse the frame.
#[test]
fn page_find_takes_role_or_name_alone_and_names_a_bad_argument() {
    let full = |role: &str, name: &str, text: &str, limit: &str| {
        format!(
            r#"{{"op":"page_find","lease":"L","role":{role},"name":{name},"text":{text},"within_ref":null,"limit":{limit}}}"#
        )
    };
    let named =
        |field: &str| format!(r#"{{"ok":false,"error":"InvalidRequest","field":"{field}"}}"#);
    let x201 = format!(r#""{}""#, "x".repeat(201));
    let cases: Vec<(String, String)> = vec![
        (
            full(r#""textbox""#, "null", "null", "10"),
            "page_find".into(),
        ),
        (full("null", r#""ask""#, "null", "10"), "page_find".into()),
        (
            full(r#""button""#, r#""Chat""#, "null", "5"),
            "page_find".into(),
        ),
        (full("null", "null", r#""Chat""#, "5"), "page_find".into()),
        (
            r#"{"op":"page_find","lease":"L","role":"textbox"}"#.into(),
            "page_find".into(),
        ),
        (
            r#"{"op":"page_find","lease":"L","name":"Chat","text":null}"#.into(),
            "page_find".into(),
        ),
        (
            full("null", "null", "null", "10"),
            named("role, name or text"),
        ),
        (full(r#""""#, "null", "null", "10"), named("role")),
        (full("null", "5", "null", "10"), named("name")),
        (full("null", "null", &x201, "10"), named("text")),
        (full(r#""b""#, "null", "null", "0"), named("limit")),
        (
            r#"{"op":"page_find","lease":"L","role":"b","within_ref":""}"#.into(),
            named("within_ref"),
        ),
    ];
    for (frame, want) in &cases {
        assert_eq!(outcome(frame), *want, "{frame}");
    }
}

// #12639 AC6: a URL below the floor is refused InvalidUrl naming the policy and how to allow the
// origin, never bare; that holds for the broker's own check and for a worker's relayed refusal.
#[test]
fn an_invalid_url_names_the_policy_and_how_to_allow_the_origin() {
    use crate::refusal::{URL_NEXT, URL_POLICY, with_url_policy};
    let want = format!(
        r#"{{"ok":false,"error":"InvalidUrl","policy":"{URL_POLICY}","next":"{URL_NEXT}"}}"#
    );
    for url in [
        "http://example.com/",
        "http://[::1]:7890/",
        "ftp://a.test/",
        "http://10.0.0.5:8080/",
    ] {
        for frame in [
            format!(r#"{{"op":"open_tab","request_id":"r","url":"{url}"}}"#),
            format!(r#"{{"op":"page_navigate","lease":"L","request_id":"r","url":"{url}"}}"#),
        ] {
            assert_eq!(outcome(&frame), want, "{frame}");
        }
    }
    // The remedy names both admitted shapes.
    for part in ["https", "127.0.0.1", "localhost"] {
        assert!(URL_NEXT.contains(part), "{part}");
    }
    let relayed = with_url_policy(Refusal::new("InvalidUrl"));
    assert_eq!(relayed.response().dumps(false).unwrap_or_default(), want);
    let other = Refusal::new("StaleElement");
    assert_eq!(with_url_policy(other.clone()), other);
    let named = Refusal::new("InvalidUrl").with("policy", "x");
    assert_eq!(with_url_policy(named.clone()), named);
}

#[test]
fn key_allowed_matches_python_categories() {
    let cases = [
        ("a", true),
        ("é", true),
        (" ", true),
        ("Space", true),
        ("\t", false),
        ("\u{ad}", false),
        ("\u{378}", false),
        ("\u{1F600}", true),
        ("\u{3000}", false),
        ("\u{e000}", false),
        ("ab", false),
        ("", false),
    ];
    for (key, want) in cases {
        assert_eq!(key_allowed(&Json::from(key)), want, "{key:?}");
    }
    assert!(!key_allowed(&Json::Int(1)));
    assert_eq!(keycat().len(), 712, "table parsed whole");
}

#[test]
fn clicked_and_shaped_match_python() {
    let ok = [
        r#"{"document":"d"}"#,
        r#"{"document":"d","dialog":{"type":"alert","message":"","accepted":false}}"#,
    ];
    for raw in ok {
        assert_eq!(clicked(&parse(raw)), Ok(parse(raw)), "{raw}");
    }
    let refused = [
        r#"{"document":"d","dialog":{"type":"other","message":"","accepted":false}}"#,
        r#"{"document":"d","dialog":null}"#,
        r#"{"document":1}"#,
        r#"{"dialog":{}}"#,
    ];
    for raw in refused {
        assert_eq!(
            clicked(&parse(raw)),
            Err(Refusal::new("BrowserRefused")),
            "{raw}"
        );
    }
    // `bool` is not `int`, and a float total is allowed only where the shape says so.
    assert!(shaped(&parse(r#"{"window":true,"focused":true}"#), SWITCHED).is_err());
    assert!(shaped(&parse(r#"{"window":1,"focused":true,"x":1}"#), SWITCHED).is_err());
    assert!(shaped(&parse(r#"{"window":1,"focused":true}"#), SWITCHED).is_ok());
}

/// #12446: a click result's `path` is `trusted` or `script`; only `script`
/// carries the refused attach's `holder`, one of the two that fall back.
#[test]
fn a_click_result_names_its_path() {
    let ok = [
        r#"{"document":"d","path":"trusted"}"#,
        r#"{"document":"d","path":"script","holder":"extension-frame"}"#,
        r#"{"document":"d","path":"script","holder":"unknown","dialog":{"type":"alert","message":"","accepted":false}}"#,
    ];
    for raw in ok {
        assert_eq!(clicked(&parse(raw)), Ok(parse(raw)), "{raw}");
    }
    let refused = [
        r#"{"document":"d","path":"cdp"}"#,
        r#"{"document":"d","path":"script"}"#,
        r#"{"document":"d","path":"script","holder":"trusty-browser"}"#,
        r#"{"document":"d","path":"trusted","holder":"unknown"}"#,
        r#"{"document":"d","holder":"unknown"}"#,
        r#"{"document":"d","path":1}"#,
    ];
    for raw in refused {
        assert_eq!(
            clicked(&parse(raw)),
            Err(Refusal::new("BrowserRefused")),
            "{raw}"
        );
    }
}

#[test]
fn journal_copy_and_equality_follow_python() {
    let request =
        parse(r#"{"op":"page_upload","files":[{"name":"a","type":"t","data":"aGk="}],"z":1}"#);
    let want = r#"{"op":"page_upload","files":[{"name":"a","type":"t","data":"96e3186af2815065fbc894de1bdadda7830527fffdba6bdd709789cf0ee79a6a"}],"z":1}"#;
    assert_eq!(
        remembered(&request).dumps(false).ok().as_deref(),
        Some(want)
    );
    // Python: {"a":1,"b":[1.0,True]} == {"b":[1,1],"a":True} is True.
    assert!(py_eq(
        &parse(r#"{"a":1,"b":[1.0,true]}"#),
        &parse(r#"{"b":[1,1],"a":true}"#)
    ));
    assert!(!py_eq(&parse(r#"{"a":"1"}"#), &parse(r#"{"a":1}"#)));
    assert!(!py_eq(&parse(r#"{"a":1}"#), &parse(r#"{"a":1,"b":null}"#)));
}

/// #14053: `page_replace_text` needs a non-empty `find`, a one-line `replace`
/// that may be empty, and an `occurrence` of 1 or more; a refusal names the field.
#[test]
fn page_replace_text_names_the_field_it_refuses() {
    let frame = |rest: &str| {
        format!(r#"{{"op":"page_replace_text","lease":"L","request_id":"r","ref":"e"{rest}}}"#)
    };
    let x8193 = "x".repeat(8193);
    let named =
        |field: &str| format!(r#"{{"ok":false,"error":"InvalidRequest","field":"{field}"}}"#);
    let ok = "page_replace_text".to_owned();
    let cases = [
        (r#","find":"a","replace":"b""#.to_owned(), ok.clone()),
        (
            r#","find":"a","replace":"","occurrence":null"#.into(),
            ok.clone(),
        ),
        (r#","find":"a","replace":"b","occurrence":2"#.into(), ok),
        (r#","find":"","replace":"b""#.into(), named("find")),
        (r#","find":7,"replace":"b""#.into(), named("find")),
        (format!(r#","find":"{x8193}","replace":"b""#), named("find")),
        (r#","find":"a","replace":"b\nc""#.into(), named("replace")),
        (r#","find":"a","replace":null"#.into(), named("replace")),
        (
            format!(r#","find":"a","replace":"{x8193}""#),
            named("replace"),
        ),
        (
            r#","find":"a","replace":"b","occurrence":0"#.into(),
            named("occurrence"),
        ),
        (
            r#","find":"a","replace":"b","occurrence":"1""#.into(),
            named("occurrence"),
        ),
        (
            r#","find":"a","replace":"b","text":"c""#.into(),
            BARE.to_owned(),
        ),
        (r#","find":"a""#.into(), BARE.to_owned()),
    ];
    for (rest, want) in cases {
        assert_eq!(outcome(&frame(&rest)), want, "{rest}");
    }
}

/// #12777: `attributes` is optional and takes a bool only; `page_find` names the field.
#[test]
fn attributes_must_be_a_bool() {
    let find = r#""op":"page_find","role":"b""#;
    let named = r#"{"ok":false,"error":"InvalidRequest","field":"attributes"}"#;
    for (op, name, refused) in [
        (r#""op":"page_read""#, "page_read", BARE),
        (find, "page_find", named),
    ] {
        for good in ["true", "false"] {
            let frame = format!(r#"{{{op},"lease":"L","attributes":{good}}}"#);
            assert_eq!(outcome(&frame), name, "{frame}");
        }
        for bad in ["1", r#""true""#, "null", r#"["class"]"#] {
            let frame = format!(r#"{{{op},"lease":"L","attributes":{bad}}}"#);
            assert_eq!(outcome(&frame), refused, "{frame}");
        }
    }
}
