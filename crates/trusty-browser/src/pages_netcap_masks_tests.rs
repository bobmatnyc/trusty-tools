//! Hiding the active request headers in a capture (#14102); invented values.

use std::sync::Arc;

use super::*;
use crate::pages_netcap_redact::{Limits, entry};

/// Holds each character JSON or a URL writes in another way.
const CANARY: &str = r#"CANARY 14102/a+b%"q\z"#;

fn masks(pairs: &[(&str, &str)]) -> Arc<CaptureMasks> {
    let masks = CaptureMasks::default();
    for (name, value) in pairs {
        masks.add(name, &SecretValue::new(*value));
    }
    Arc::new(masks)
}

fn hide(text: &str, value: &str) -> String {
    let masks = masks(&[("X-A", value)]);
    let mut text = text.to_owned();
    mask_text(&masks.list(), &mut text);
    text
}

fn body(text: &str, pairs: &[(&str, &str)]) -> String {
    let mut text = text.to_owned();
    mask_body(&masks(pairs).list(), &mut text);
    text
}

/// One entry of the worker, with `fields` over the defaults.
fn raw(fields: Vec<(&str, Json)>) -> Json {
    let mut raw = Json::object([
        ("target", Json::from("tab")),
        ("method", Json::from("GET")),
        ("url", Json::from("https://app.example.test/v1/p")),
        ("mime_type", Json::from("application/json")),
        ("started_ms", Json::Int(1)),
    ]);
    for (k, v) in fields {
        raw.insert(k, v);
    }
    raw
}

fn written(raw: &Json, masks: Arc<CaptureMasks>) -> (String, Counts) {
    let limits = Limits {
        trace: "t".to_owned(),
        bodies: true,
        url_filter: None,
        max_body: 1 << 20,
        masks,
    };
    let mut counts = Counts::default();
    let line = entry(raw, 0, &limits, &mut counts).expect("entry");
    let line = line.expect("kept").dumps(false).expect("dumps");
    (line, counts)
}

#[test]
fn the_value_is_found_in_its_encoded_forms() {
    let encoded = "CANARY%2014102%2Fa%2Bb%25%22q%5Cz";
    let twice = encoded.replace('%', "%25");
    let json = Json::from(CANARY).dumps(false).expect("dumps");
    let nested = Json::from(json.as_str()).dumps(false).expect("dumps");
    let unicode: String = CANARY.bytes().map(|b| format!("\\u{b:04X}")).collect();
    for text in [
        CANARY,
        encoded,
        &encoded.to_lowercase().replace("canary", "CANARY"),
        &encoded.replace("%20", "+"),
        &twice,
        json.trim_matches('"'),
        &json.trim_matches('"').replace('/', r"\/"),
        nested.trim_matches('"').trim_matches(['\\', '"']),
        &unicode,
    ] {
        assert_eq!(hide(&format!("a={text}&b"), CANARY), format!("a={MASK}&b"));
    }
    // Overlapping starts, repeats and near misses.
    assert_eq!(hide("aab-aaab", "aab"), format!("{MASK}-a{MASK}"));
    assert_eq!(hide("caf\u{e9} aa", "aab"), "caf\u{e9} aa");
    assert_eq!(hide("%6", "o"), "%6");
    assert_eq!(hide(r"\u00", "o"), r"\u00");
}

/// A value that is the start of another leaves no tail of the longer one.
#[test]
fn the_longest_value_is_masked_first() {
    let both = masks(&[("X-A", "abc"), ("X-B", "abc-tail")]);
    let mut text = "abc-tail abc".to_owned();
    assert_eq!(mask_text(&both.list(), &mut text), 2);
    assert_eq!(text, format!("{MASK} {MASK}"));
}

#[test]
fn a_json_body_is_masked_by_name_and_by_value() {
    let a = &[("X-Preview-Id", "v-1")];
    for (text, want) in [
        (
            r#"{"X-Preview-Id":"other","n":1}"#,
            r#"{"X-Preview-Id":"[REDACTED]","n":1}"#,
        ),
        (
            r#"{"xPreviewId":{"deep":1}}"#,
            r#"{"xPreviewId":"[REDACTED]"}"#,
        ),
        (
            r#"[{"name":"x-preview-id","value":"other"}]"#,
            r#"[{"name":"x-preview-id","value":"[REDACTED]"}]"#,
        ),
        (
            r#"["x-preview-id","other"]"#,
            r#"["x-preview-id","[REDACTED]"]"#,
        ),
        (
            r#"{"echo":["got v-1."]}"#,
            r#"{"echo":["got [REDACTED]."]}"#,
        ),
        (r#"{"v-1":2}"#, r#"{"[REDACTED]":2}"#),
        (")]}'\n[\"v-1\"]", r#"["[REDACTED]"]"#),
        (
            r#"["{\"x-preview-id\":\"o\"}"]"#,
            r#"["{\"x-preview-id\":\"[REDACTED]\"}"]"#,
        ),
    ] {
        let (got, want) = (body(text, a), Json::parse(want.as_bytes()).expect("json"));
        assert_eq!(Json::parse(got.as_bytes()).expect("json"), want, "{text}");
    }
    // A numeric value echoed as a number, one too long for an integer included.
    let long = "123456789012345678901234567890";
    for value in ["4242", long] {
        let got = body(&format!(r#"{{"id":{value},"n":7}}"#), &[("X-A", value)]);
        assert!(got.contains(MASK) && got.contains('7'), "{got}");
        assert!(!got.contains("1234567") && !got.contains("4242"), "{got}");
    }
    // Nothing active in it: byte for byte.
    let plain = r#"{ "id" : 1.50 }"#;
    assert_eq!(body(plain, a), plain);
}

#[test]
fn an_active_header_is_masked_in_every_place() {
    let headers = |rows: &[(&str, &str)]| {
        Json::object(rows.iter().map(|(k, v)| (k.to_string(), Json::from(*v))))
    };
    let echo = Json::object([("seen", Json::from(CANARY))]);
    let echo = echo.dumps(false).expect("dumps");
    let raw = raw(vec![
        (
            "url",
            Json::from(
                "https://app.example.test/CANARY%2014102%2Fa%2Bb%25%22q%5Cz/p?x-plain=other&k=1",
            ),
        ),
        ("status_text", Json::from(CANARY)),
        ("failed", Json::from(CANARY)),
        ("resource_type", Json::from("Fetch")),
        (
            "request_headers",
            headers(&[
                ("x-PLAIN", "other"),
                ("Content-Type", "application/json"),
                ("Referer", "https://app.example.test/?X-Plain=other"),
            ]),
        ),
        (
            "response_headers",
            headers(&[("X-Echo", CANARY), (CANARY, "1")]),
        ),
        ("request_body", Json::Str(echo.clone())),
        ("response_body", Json::Str(echo)),
    ]);
    // Without the masks the value is written: the shared rules do not know it.
    let (open, _) = written(&raw, Arc::default());
    assert!(open.contains("CANARY") && open.contains("other"));
    let (line, counts) = written(&raw, masks(&[("X-Plain", CANARY)]));
    assert!(
        !line.contains("CANARY") && !line.contains("other"),
        "{line}"
    );
    assert!(line.contains("k=1") && line.contains("Fetch"), "{line}");
    assert_eq!((counts.headers, counts.query, counts.body_keys), (4, 2, 4));
}

/// The shared rules would mask `token=` up to the first space and keep the
/// rest. This covers the broker's rules on a whole value only: a value the
/// extension already cut is not recognised, so the extension must mask first.
#[test]
fn no_other_broker_rule_leaves_a_tail_of_a_whole_value() {
    let text = r#"{"note":"token=CANARY one two"}"#;
    let raw = raw(vec![("response_body", Json::from(text))]);
    let (line, _) = written(&raw, masks(&[("X-A", "CANARY one two")]));
    assert!(!line.contains("two"), "{line}");
}

#[test]
fn a_mask_never_shows_its_value_and_ignores_an_empty_one() {
    let shown = format!("{:?}", masks(&[("X-A", CANARY)]));
    assert!(!shown.contains("CANARY") && !shown.contains("X-A"));
    assert!(masks(&[("X-A", "")]).list().is_empty());
}

/// The scan runs on page-controlled text; squared, this body takes minutes.
#[test]
fn a_long_run_of_backslashes_is_scanned_in_bounded_time() {
    let (done, waited) = std::sync::mpsc::channel();
    // A thread, so the old scan fails this test instead of holding it.
    std::thread::spawn(move || {
        let text = "\\".repeat(1 << 20);
        let _ = done.send(hide(&text, CANARY) == text);
    });
    let same = waited.recv_timeout(std::time::Duration::from_secs(30));
    assert_eq!(same, Ok(true));
}

#[test]
fn a_quote_four_layers_deep_is_matched() {
    let mut text = r#"a"b"#.to_owned();
    for _ in 0..4 {
        text = Json::from(text.as_str()).dumps(false).expect("dumps");
        text = text[1..text.len() - 1].to_owned();
    }
    assert_eq!(text, format!("a{}\"b", "\\".repeat(15)));
    assert_eq!(hide(&text, r#"a"b"#), MASK);
}

/// #14102 D5: a set repeated during a capture must not add scans to every text.
#[test]
fn a_repeated_set_adds_no_second_mask() {
    let list = CaptureMasks::default();
    let value = SecretValue::new("Bearer one two");
    for _ in 0..3 {
        list.add("X-Preview", &value);
    }
    assert_eq!(
        list.list().len(),
        2,
        "the value and the part after its scheme"
    );
    list.add("X-Other", &value);
    assert_eq!(list.list().len(), 4, "another name is another mask");
}

#[test]
fn the_part_after_a_scheme_is_masked_alone() {
    for value in ["Bearer CANARY-1", "bearer  CANARY-1", "Token CANARY-1"] {
        assert_eq!(hide("got CANARY-1.", value), format!("got {MASK}."));
        assert_eq!(
            hide(&format!("got {value}."), value),
            format!("got {MASK}.")
        );
    }
    // Any other first word is part of the value, and the scheme is no secret.
    assert_eq!(hide("one two", "CANARY one"), "one two");
    assert_eq!(hide("Bearer other", "Bearer CANARY-1"), "Bearer other");
}

/// The extension's real output, pinned by `tests/extension/test_header_masks.mjs`, holds no piece of a value
/// that its own rules would have cut, before and after the broker's check.
#[test]
fn the_extensions_output_passes_the_brokers_check() {
    let sent = Json::parse(include_bytes!("../tests/fixtures/header_capture.json")).expect("json");
    for (value, pieces) in [
        ("CANARY one two", &["CANARY", "one", "two"][..]),
        ("p4ss,Zx9&Qr", &["p4ss", "Zx9", "Qr"][..]),
    ] {
        let Some(Json::Array(entries)) = sent.get(value) else {
            panic!("no entries for {value}");
        };
        assert_eq!(entries.len(), 1);
        let extension = entries[0].dumps(false).expect("dumps");
        let (broker, _) = written(&entries[0], masks(&[("X-Preview-Id", value)]));
        for text in [&extension, &broker] {
            assert!(text.contains(MASK), "{text}");
            for piece in pieces {
                assert!(!text.contains(piece), "{piece} in {text}");
            }
        }
    }
}
