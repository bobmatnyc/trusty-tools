//! Unit tests of `pages_timing` (#13486): settings as data, the broker's second
//! redaction, and the reply wait.

use super::*;
use crate::pages;
use crate::refusal::MUTATING;

const SECRET: &str = "SECRET-13486";

fn timing(extra: &str) -> Json {
    let text = format!(r#"{{"op":"page_timing","lease":"L1"{extra}}}"#);
    Json::parse(text.as_bytes()).expect("json")
}

fn field_of(r: &Refusal) -> Option<&Json> {
    r.details.iter().find(|(k, _)| k == "field").map(|(_, v)| v)
}

/// DOC-97 4.2, 5.2: every setting is data; a code-like or unknown field, an
/// unknown kind and a value over its ceiling are `InvalidRequest`.
#[test]
fn page_timing_settings_are_data_only() {
    for ok in [
        "",
        r#","kinds":null,"trace_id":null"#,
        r#","kinds":["lcp","paint"],"window_ms":30000,"max_entries":200"#,
        r#","focus_emulation":false,"trace_id":"run-1.a_b""#,
        r#","window_ms":0,"max_entries":1"#,
    ] {
        assert_eq!(pages::validate(&timing(ok)), Ok("page_timing"), "{ok}");
    }
    // A field outside the table is refused bare, before any setting is read.
    for unknown in [
        r#","script":"alert(1)""#,
        r#","expression":"document.cookie""#,
        r#","function":"() => 1""#,
        r#","selector":"body""#,
        r#","url":"https://example.test/""#,
        r#","request_id":"r1""#,
    ] {
        let got = pages::validate(&timing(unknown));
        assert_eq!(got, Err(Refusal::new("InvalidRequest")), "{unknown}");
    }
    for (bad, field) in [
        (r#","kinds":[]"#, "kinds"),
        (r#","kinds":["paint","eval"]"#, "kinds"),
        (r#","kinds":["lcp","lcp"]"#, "kinds"),
        (r#","kinds":"lcp""#, "kinds"),
        (r#","window_ms":30001"#, "window_ms"),
        (r#","window_ms":-1"#, "window_ms"),
        (r#","window_ms":1.5"#, "window_ms"),
        (r#","max_entries":0"#, "max_entries"),
        (r#","max_entries":201"#, "max_entries"),
        (r#","focus_emulation":"yes""#, "focus_emulation"),
        (r#","trace_id":"has space""#, "trace_id"),
        (r#","trace_id":"""#, "trace_id"),
    ] {
        let got = pages::validate(&timing(bad)).expect_err(bad);
        assert_eq!(got.code, "InvalidRequest", "{bad}");
        assert_eq!(field_of(&got), Some(&Json::from(field)), "{bad}");
    }
    let long = format!(r#","trace_id":"{}""#, "a".repeat(65));
    assert!(pages::validate(&timing(&long)).is_err());
    // DOC-97 5.2: a lost reply is retried, not OutcomeUnknown.
    assert!(!MUTATING.contains(&OP));
}

fn observed<'a>(kinds: &'a [&'static str]) -> Observed<'a> {
    Observed {
        kinds,
        max: 50,
        window: Json::Int(0),
    }
}

/// A worker reply with every kind, seeded with values no result may carry.
fn raw(page: &str, reason: &str) -> Json {
    let drawn = reason == "null";
    let text = format!(
        r#"{{"document":"doc-1","page":"{page}","drawn":{drawn},"drawn_reason":{reason},"stopped":null,
        "cookie":"{SECRET}","headers":{{"Authorization":"{SECRET}"}},"text":"{SECRET}",
        "navigation":{{"type":"navigate","ttfb_ms":120.04,"dom_content_loaded_ms":640,"load_ms":980.56,"transfer_size":5120,"name":"{SECRET}"}},
        "paint":{{"first_paint_ms":700,"first_contentful_paint_ms":null}},
        "lcp":{{"time_ms":812.06,"size":48000,"element":"img id={SECRET}","url":"{SECRET}"}},
        "interactions":[{{"kind":"click","start_ms":1500,"duration_ms":96,"input_delay_ms":8.25,"processing_ms":32.25,"presentation_delay_ms":55.5,"target":"button"}}],
        "layout_shift":{{"score":0.05123,"count":1,"entries":[{{"start_ms":900,"value":0.05123,"sources":"{SECRET}"}}]}},
        "truncated":{{"interactions":0,"layout_shift":2}}}}"#
    );
    Json::parse(text.as_bytes()).expect("json")
}

/// DOC-97 4.8: the broker keeps the contract's keys only, cuts the page to
/// origin plus path, turns id-like segments into `:id`, and names elements by
/// tag only; a kind the caller did not ask for is absent.
#[test]
fn the_broker_rebuilds_a_redacted_result() {
    let page =
        format!("https://u:{SECRET}@app.example/portfolio/12345/summary?token={SECRET}#{SECRET}");
    let got = shaped(&raw(&page, "null"), &observed(&KINDS)).expect("shaped");
    let text = got.dumps(false).expect("dumps");
    assert!(!text.contains(SECRET), "{text}");
    assert_eq!(
        text,
        r#"{"document":"doc-1","page":"https://app.example/portfolio/:id/summary","drawn":true,"drawn_reason":null,"window_ms":0,"stopped":null,"navigation":{"type":"navigate","ttfb_ms":120.0,"dom_content_loaded_ms":640.0,"load_ms":980.6,"transfer_size":5120},"paint":{"first_paint_ms":700.0,"first_contentful_paint_ms":null},"lcp":{"time_ms":812.1,"size":48000,"element":null},"interactions":[{"kind":"click","start_ms":1500.0,"duration_ms":96.0,"input_delay_ms":8.3,"processing_ms":32.3,"presentation_delay_ms":55.5,"target":"button"}],"layout_shift":{"score":0.0512,"count":1,"entries":[{"start_ms":900.0,"value":0.0512}]},"truncated":{"interactions":0,"layout_shift":2}}"#
    );
    let uuid = "https://app.example/a/0f8fad5b-d9cb-469f-a165-70867728950e/b";
    assert_eq!(
        redact_page(uuid).as_deref(),
        Some("https://app.example/a/:id/b")
    );
    assert_eq!(redact_page("chrome://settings/"), None);
    // background_load nulls lcp and keeps the other requested kinds; unrequested kinds are absent.
    let some = shaped(
        &raw("https://app.example/", r#""background_load""#),
        &observed(&["paint", "lcp"]),
    )
    .expect("shaped");
    assert_eq!(some.get("lcp"), Some(&Json::Null));
    assert_eq!(some.get("drawn"), Some(&Json::Bool(false)));
    assert!(some.get("paint").is_some_and(|p| *p != Json::Null));
    assert_eq!(some.get("navigation"), None);
    assert_eq!(some.get("interactions"), None);
}

/// A reply off the contract is `BrowserRefused`, never relayed in part.
#[test]
fn a_malformed_observation_is_refused() {
    let base = raw("https://app.example/", "null");
    let refused = Err(Refusal::new("BrowserRefused"));
    let mut wrong = base.clone();
    wrong.insert("drawn", Json::Bool(false));
    assert_eq!(
        shaped(&wrong, &observed(&KINDS)),
        refused,
        "drawn disagrees"
    );
    let mut wrong = base.clone();
    wrong.insert("drawn_reason", Json::from("other"));
    assert_eq!(shaped(&wrong, &observed(&KINDS)), refused, "unknown reason");
    let mut wrong = base.clone();
    wrong.insert("stopped", Json::from("budget"));
    assert_eq!(shaped(&wrong, &observed(&KINDS)), refused, "unknown stop");
    let mut wrong = base;
    wrong.insert("navigation", Json::from("navigate"));
    assert_eq!(
        shaped(&wrong, &observed(&KINDS)),
        refused,
        "kind not an object"
    );
}

#[test]
fn extra_wait_covers_the_window_only_for_page_timing() {
    let args = [("tab", Json::Int(7)), ("window_ms", Json::Int(2500))];
    assert_eq!(extra_wait(OP, &args), 2.5);
    assert_eq!(extra_wait("page_read", &args), 0.0);
    assert_eq!(extra_wait(OP, &[("window_ms", Json::Int(90_000))]), 30.0);
}

/// #13486 (security review): an opaque token segment of 20 or more
/// `[A-Za-z0-9_-]` with a digit or an uppercase letter is masked like a digit
/// or UUID segment; a lowercase word slug, a 19-character word and a segment
/// with another character are kept.
#[test]
fn a_page_path_masks_ids_and_opaque_tokens() {
    for (url, page) in [
        (
            "https://app.example/s/tok_AbCdEfGhIjKlMnOp/view",
            "https://app.example/s/:id/view",
        ),
        (
            "https://app.example/portfolio-summary-dashboard/quarterly_revenue_report",
            "https://app.example/portfolio-summary-dashboard/quarterly_revenue_report",
        ),
        (
            "https://app.example/nineteen-characters/42",
            "https://app.example/nineteen-characters/:id",
        ),
        (
            "https://app.example/a.very.long.dotted.segment.name",
            "https://app.example/a.very.long.dotted.segment.name",
        ),
        (
            "http://127.0.0.1:8765/r/eyJhbGciOiJIUzI1NiJ9-x_y?q=1",
            "http://127.0.0.1:8765/r/:id",
        ),
    ] {
        assert_eq!(redact_page(url).as_deref(), Some(page), "{url}");
    }
}
