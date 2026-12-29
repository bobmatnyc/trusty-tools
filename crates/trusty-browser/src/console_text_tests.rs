//! Tests of the console text rules (#11213). `tests/fixtures/console_text.json` is the one table
//! of cases both layers answer; `tests/js/console_text.test.mjs` reads it for the extension.

use std::time::{Duration, Instant};

use trusty_secrets::SecretValue;

use super::*;
use crate::pages_netcap_masks::CaptureMasks;
use crate::pyjson::Json;

/// Fewest cases the table may hold, so a table that is not read cannot pass.
const CASES: usize = 182;

fn table() -> Json {
    Json::parse(include_bytes!("../tests/fixtures/console_text.json")).expect("table")
}

fn count(v: &Json) -> usize {
    match v {
        Json::Int(n) => usize::try_from(*n).expect("count"),
        other => panic!("not a count: {other:?}"),
    }
}

/// A string, or a list of strings and `[text, n]` repeats, joined.
fn joined(v: &Json) -> String {
    match v {
        Json::Str(s) => s.clone(),
        Json::Array(parts) => parts
            .iter()
            .map(|p| match p {
                Json::Array(pair) => joined(&pair[0]).repeat(count(&pair[1])),
                p => joined(p),
            })
            .collect(),
        other => panic!("not text: {other:?}"),
    }
}

fn list<'a>(v: &'a Json, key: &str) -> &'a [Json] {
    match v.get(key) {
        Some(Json::Array(items)) => items,
        _ => &[],
    }
}

fn masks(values: &[String]) -> CaptureMasks {
    let masks = CaptureMasks::default();
    for v in values {
        masks.add("X-Preview-Id", &SecretValue::new(v.as_str()));
    }
    masks
}

/// Why: the extension and the broker must hide the same text. What: every case gives its answer,
/// and the answer passed through again stays as it is, since the broker reads what the extension
/// already masked. Test: this one.
#[test]
fn the_shared_table_gives_the_listed_answers() {
    let table = table();
    let cases = list(&table, "cases");
    assert!(cases.len() >= CASES, "{} cases", cases.len());
    let mut wrong = Vec::new();
    for case in cases {
        let name = case.get("name").and_then(Json::as_str).expect("name");
        let headers = masks(&list(case, "headers").iter().map(joined).collect::<Vec<_>>());
        let limit = case.get("limit").map_or(MAX_TEXT, count);
        let got = clean(&joined(case.get("in").expect("in")), limit, &headers);
        let want = match case.get("out") {
            Some(Json::Null) | None => None,
            Some(v) => Some(Cleaned {
                text: joined(v),
                cut: matches!(case.get("cut"), Some(Json::Bool(true))),
            }),
        };
        if got != want {
            wrong.push(format!("{name}:\n   got {got:?}\n  want {want:?}"));
        } else if let Some(first) = got {
            let again = clean(&first.text, limit, &headers).map(|c| c.text);
            if again.as_ref() != Some(&first.text) {
                wrong.push(format!("{name}, a second time: {again:?}"));
            }
        }
    }
    let n = wrong.len();
    assert!(wrong.is_empty(), "{n} wrong:\n{}", wrong.join("\n"));
}

#[test]
fn a_whole_url_field_is_reduced() {
    let table = table();
    let urls = list(&table, "urls");
    assert!(!urls.is_empty());
    for pair in urls {
        let Json::Array(pair) = pair else {
            panic!("pair")
        };
        let raw = joined(&pair[0]);
        assert_eq!(clean_url(&raw, &masks(&[])), joined(&pair[1]), "{raw}");
    }
    let hidden = clean_url("https://a.example/CANARY", &masks(&["CANARY".to_owned()]));
    assert_eq!(hidden, "https://a.example/[REDACTED]");
}

/// Why: a page controls this text, so no input may cost more than linear time. What: each hostile
/// 64 KiB text ends within a bound that a scan of its length squared (4 billion steps) misses;
/// the best of three runs counts, so a busy machine does not fail it. Test: this one.
#[test]
fn hostile_64_kib_texts_end_in_bounded_time() {
    let units = [
        "a",
        "-",
        ".",
        "1",
        "4 ",
        "4-",
        "%25",
        "\\",
        "\"",
        "'",
        ":",
        "/",
        "?a=",
        "://",
        "a://",
        "https://",
        "eyJ",
        "eyJaaaaa.",
        "ghp_",
        "sk-",
        "SG.",
        "token",
        "token ",
        "token\"",
        "token:",
        "token \"",
        "token]",
        "key=",
        "Bearer ",
        "\u{1b}",
        "\u{1b}]",
        "\u{1b}[",
        "\u{200b}",
        "\n",
        " ",
        "token\n",
        "-----BEGIN ",
        "-----BEGIN PRIVATE KEY",
        "-----END ",
        "a+",
        "a/",
        "/a?",
        "…",
        "a-",
        "[REDACTED]",
        "aaaaaaaa-aaaa-",
        "\u{fe0f}",
        "token\\\"",
        "a%",
        "https://a/?",
    ];
    let long = "a".repeat(8 * 1024 - 1) + "b";
    let headers = masks(&[long, "a a".to_owned(), "%%%%".to_owned()]);
    for unit in units {
        for tail in ["", "!"] {
            let fill = (MAX_RAW - tail.len()) / unit.len();
            let text = unit.repeat(fill) + tail;
            for headers in [&masks(&[]), &headers] {
                let best = (0..3)
                    .map(|_| {
                        let start = Instant::now();
                        assert!(clean(&text, MAX_TEXT, headers).is_some());
                        start.elapsed()
                    })
                    .find(|t| *t < Duration::from_secs(2));
                assert!(
                    best.is_some(),
                    "{unit:?} repeated took over 2 s three times"
                );
            }
        }
    }
}
