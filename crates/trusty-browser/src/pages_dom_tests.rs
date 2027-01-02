//! #14814: what `page_dom` accepts as a request, a lease and a worker reply.

use super::*;

const ID: &str = "0123456789abcdef0123456789abcdef";

fn page(offset: i64, html: &str, total: i64, next: Json) -> Json {
    let top = Json::object([
        ("id", Json::Int(0)),
        ("origin", Json::from("https://a.test")),
        ("url", Json::from("https://a.test/")),
        ("document", Json::from("d1")),
    ]);
    Json::object([
        ("document", Json::from("d1")),
        ("origin", Json::from("https://a.test")),
        ("html", Json::from(html)),
        ("marker", Json::from("0123456789")),
        ("offset", Json::Int(offset)),
        ("total", Json::Int(total)),
        ("next_cursor", next),
        ("missing", Json::Array(Vec::new())),
        ("frames", Json::Array(vec![top])),
        ("denied_frames", Json::Array(Vec::new())),
    ])
}

fn at(offset: i64) -> Json {
    Json::from(format!("{ID}.{offset}"))
}

fn missing(kind: &str, count: i64) -> Json {
    Json::object([("kind", Json::from(kind)), ("count", Json::Int(count))])
}

#[test]
fn a_cursor_is_null_or_well_formed() {
    let ask = |v: Json| validate(OP, &Json::object([("cursor", v)]));
    assert!(ask(Json::Null).is_ok() && ask(at(7)).is_ok());
    assert!(validate(OP, &Json::object([("op", Json::from(OP))])).is_ok());
    for bad in [
        Json::Int(5),
        Json::from(""),
        Json::from(ID),
        Json::from(format!("{ID}.-1")),
        Json::from(format!("{ID}.12345678")),
        Json::from(format!("{}.1", ID.to_uppercase())),
        Json::from("zz-page-text.1"),
    ] {
        let exc = ask(bad).expect_err("refused");
        assert_eq!(exc.code, "InvalidRequest");
        let told = exc.response().dumps(true).expect("json");
        assert!(!told.contains("zz-"), "{told}");
    }
}

#[test]
fn only_a_lease_with_an_attached_page_may_read() {
    // #14815: also after the lease was handed to another session.
    for handed in [false, true] {
        let pin = Pin {
            row_id: "r1".into(),
            document: "d1".into(),
            url: "https://a.test/".into(),
            handed,
        };
        assert!(may_read(Some(&pin), 7).is_ok(), "handed: {handed}");
    }
    let exc = may_read(None, 7).err().expect("refused");
    assert_eq!(exc.code, ATTACHED_ONLY);
    assert!(exc.details.iter().any(|(k, _)| k == "next"));
}

#[test]
fn only_the_last_page_of_a_whole_read_is_complete() {
    let complete = |raw: &Json, asked: &Json| {
        let got = shaped(raw, asked).expect("shaped");
        assert_eq!(got.get("notice"), Some(&Json::from(NOTICE)));
        got.get("complete") == Some(&Json::Bool(true))
    };
    assert!(complete(&page(0, "<p>", 3, Json::Null), &Json::Null));
    assert!(!complete(&page(0, "<p>", 6, at(3)), &Json::Null));
    // Offsets count UTF-16 units, as the worker does.
    let pair = page(3, "\u{1f600}x", 6, Json::Null);
    assert!(complete(&pair, &at(3)));
    let mut partial = page(0, "<p>", 3, Json::Null);
    partial.insert("missing", Json::Array(vec![missing("size_limit", 1)]));
    assert!(!complete(&partial, &Json::Null));
    let mut denied = page(0, "<p>", 3, Json::Null);
    let other = Json::object([
        ("origin", Json::from("https://b.test")),
        ("reason", Json::from("no_permission")),
    ]);
    denied.insert("denied_frames", Json::Array(vec![other]));
    assert!(!complete(&denied, &Json::Null));
}

#[test]
fn a_page_that_does_not_add_up_is_refused() {
    let with = |key: &str, value: Json| {
        let mut raw = page(0, "zz-html", 7, Json::Null);
        raw.insert(key, value);
        raw
    };
    let list = |items: Vec<Json>| Json::Array(items);
    let other = Json::from(format!("{}.14", "f".repeat(32)));
    let without = |gone: &[&str]| {
        let Json::Object(pairs) = page(0, "zz-html", 7, Json::Null) else {
            panic!("object");
        };
        Json::object(pairs.into_iter().filter(|(k, _)| !gone.contains(&&**k)))
    };
    let cases = [
        // No cursor although more is left, or a cursor that skips, repeats or never ends.
        (page(0, "zz-html", 9, Json::Null), Json::Null),
        (page(0, "zz-html", 20, at(9)), Json::Null),
        (page(0, "zz-html", 20, at(0)), Json::Null),
        (page(0, "", 20, at(0)), Json::Null),
        (page(0, "zz-html", 7, at(7)), Json::Null),
        // Another part, or another read, than the one asked for.
        (page(0, "zz-html", 7, Json::Null), at(7)),
        (page(7, "zz-html", 14, Json::Null), Json::Null),
        (page(7, "zz-html", 20, other), at(7)),
        (page(i64::MAX, "zz-html", 7, Json::Null), Json::Null),
        (with("missing", Json::Null), Json::Null),
        (
            with("missing", list(vec![missing("zz-kind", 1)])),
            Json::Null,
        ),
        (with("missing", list(vec![missing("frame", 0)])), Json::Null),
        (
            with(
                "missing",
                list(vec![missing("frame", 1), missing("frame", 1)]),
            ),
            Json::Null,
        ),
        (with("marker", Json::from("zz-marker!")), Json::Null),
        (with("next_cursor", Json::from("zz")), Json::Null),
        (with("complete", Json::Bool(true)), Json::Null),
        (without(&["missing"]), Json::Null),
        (without(&["denied_frames"]), Json::Null),
        (without(&["frames", "denied_frames"]), Json::Null),
    ];
    for (i, (raw, asked)) in cases.iter().enumerate() {
        let exc = shaped(raw, asked).expect_err("refused");
        assert_eq!(exc.code, "BrowserRefused", "case {i}");
        let told = exc.response().dumps(true).expect("json");
        assert!(!told.contains("zz-"), "case {i}: {told}");
    }
}
