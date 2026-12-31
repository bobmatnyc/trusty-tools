//! Tests of the text masks of `page_capture_network` (#13580). `tests/fixtures/secret_text.json` is
//! the one table both layers answer; `tests/js/secret_text.test.mjs` reads it for the extension.
//! Every case here gives the broker the unmasked text, as if the extension had masked nothing.

use std::time::{Duration, Instant};

use trusty_common::catchup::secret_scrub::scrub_secret_like;

use super::*;
use crate::pages_netcap_redact::{Body, Counts, redact_body, redact_headers};
use crate::pyjson::Json;

/// Fewest cases each group may hold, so a table that is not read cannot pass.
const GROUPS: [(&str, usize); 6] = [
    ("mask", 73),
    ("keep", 20),
    ("hidden", 7),
    ("older", 8),
    ("json", 6),
    ("urls", 4),
];
const MAX: usize = 2 * 1024 * 1024;

fn table() -> Json {
    Json::parse(include_bytes!("../tests/fixtures/secret_text.json")).expect("table")
}

/// A string, or a list of strings joined.
fn joined(v: &Json) -> String {
    match v {
        Json::Str(s) => s.clone(),
        Json::Array(parts) => parts.iter().map(joined).collect(),
        other => panic!("not text: {other:?}"),
    }
}

fn list<'a>(v: &'a Json, key: &str) -> &'a [Json] {
    match v.get(key) {
        Some(Json::Array(items)) => items,
        _ => &[],
    }
}

fn body(text: &str) -> String {
    let mut counts = Counts::default();
    match redact_body(text, "application/json", MAX, &mut counts) {
        Ok(Body::Kept(out)) => {
            assert_eq!(counts.body_keys == 0, out == text, "count of {text}");
            out
        }
        other => panic!("{other:?}"),
    }
}

fn dumps(pairs: &[(&'static str, &str)]) -> String {
    let pairs = pairs.iter().map(|(k, v)| (*k, Json::from(*v)));
    Json::Object(pairs.map(|(k, v)| (k.to_owned(), v)).collect())
        .dumps(false)
        .expect("dumps")
}

/// Every way a capture carries `text`: as text, as a string in a JSON body, and as one in JSON
/// text inside a string. Lists each answer that is not `want`, and each that a second pass changes.
fn wrong(name: &str, text: &str, want: &str, out: &mut Vec<String>) {
    let mut check = |place: &str, got: String, want: &str| {
        if got != want {
            out.push(format!("{name}, {place}:\n   got {got:?}\n  want {want:?}"));
        }
    };
    check("text", scrub_text(text).0, want);
    check("a second time", scrub_text(want).0, want);
    let nested = |v: &str| dumps(&[("state", &dumps(&[("note", v), ("n", "x")]))]);
    check(
        "body",
        body(&dumps(&[("note", text)])),
        &dumps(&[("note", want)]),
    );
    check("nested", body(&nested(text)), &nested(want));
}

/// Why: the broker trusts no masking of the extension, so it alone hides every shape. What: each
/// `mask` case gives its answer in each place, and `keep` texts stay. Test: this one.
#[test]
fn the_shared_text_table_gives_the_listed_answers() {
    let table = table();
    for (group, least) in GROUPS {
        assert!(list(&table, group).len() >= least, "{group}");
    }
    let mut bad = Vec::new();
    for case in list(&table, "mask") {
        let get = |k: &str| joined(case.get(k).expect(k));
        let name = format!("{}: {}", get("row"), get("name"));
        wrong(&name, &get("in"), &get("out"), &mut bad);
    }
    for text in list(&table, "keep") {
        let text = joined(text);
        wrong(&format!("keep {text}"), &text, &text, &mut bad);
    }
    assert!(bad.is_empty(), "{} wrong:\n{}", bad.len(), bad.join("\n"));
}

fn pair(v: &Json) -> (String, String) {
    match v {
        Json::Array(p) if p.len() == 2 => (joined(&p[0]), joined(&p[1])),
        other => panic!("not a pair: {other:?}"),
    }
}

/// `url` as the value of a URL header.
fn referer(url: &str) -> String {
    let headers = Json::object([("Referer", Json::from(url))]);
    let got = redact_headers(Some(&headers), &mut Counts::default()).expect("headers");
    let got = got.get("Referer").and_then(Json::as_str);
    got.expect("Referer").to_owned()
}

/// Test: this one, over the `hidden` group of the shared table.
#[test]
fn the_shared_text_table_hides_each_listed_value() {
    let table = table();
    let mut bad = Vec::new();
    for (text, value) in list(&table, "hidden").iter().map(pair) {
        assert!(text.contains(&value), "{text}");
        let note = dumps(&[("note", &text)]);
        let nested = dumps(&[("state", &note)]);
        let mut answers = vec![scrub_text(&text).0, body(&note), body(&nested)];
        if text.starts_with("https://") {
            answers.push(referer(&text));
        }
        bad.extend(answers.into_iter().filter(|got| got.contains(&value)));
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

/// Why: the extension holds a copy of [`OLDER`], and hides what these rules hide after its own older
/// ones, so the two must not drift. Test: this one, over the `older` group of the shared table.
#[test]
fn the_shared_text_table_gives_the_listed_answers_of_the_older_rules() {
    let table = table();
    let answers = list(&table, "older").iter().map(pair);
    let answers = answers.map(|(raw, want)| (run(&raw, &OLDER).0.out, want));
    let bad: Vec<_> = answers.filter(|(got, want)| got != want).collect();
    assert!(bad.is_empty(), "{bad:#?}");
}

/// Every text in `v`, the parts of a joined one and the joined one included.
fn texts(v: &Json, out: &mut Vec<String>) {
    match v {
        Json::Str(s) => out.push(s.clone()),
        Json::Array(items) => {
            if items.iter().all(|item| matches!(item, Json::Str(_))) {
                out.push(joined(v));
            }
            items.iter().for_each(|item| texts(item, out));
        }
        Json::Object(pairs) => pairs.iter().for_each(|(_, item)| texts(item, out)),
        _ => {}
    }
}

/// Names, separators, prefixes and values of many lengths, real and invented.
fn pieces() -> Vec<String> {
    let mut out: Vec<String> = [
        "api_key",
        "apikey",
        "token",
        "secret",
        "password",
        "passwd",
        "auth",
        "bearer",
        "GH_TOKEN",
        "Bearer",
        "x-auth",
        "tokens",
        "pwd",
        "passphrase",
        "credential",
        "private_key",
        "access_key",
        "api-key",
        "cookie",
        "session",
        "jwt",
        "sid",
        "key",
        "pin",
        "signature",
        "otp",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "github_pat_",
        "glpat-",
        "sk-",
        "xoxa-",
        "xoxb-",
        "xoxp-",
        "AKIA",
        "ASIA",
        "npm_",
        "AIza",
        "ya29.",
        "sk_live_",
        "SG.",
        "hvs.",
        "zqz_",
        "qqx-",
        "ZZQA",
        "invented_",
        "made-up-",
        "=",
        ":",
        " ",
        "  ",
        "\t",
        "\n",
        "\"",
        "'",
        ".",
        "..",
        "/",
        "+",
        "-",
        "_",
        ",",
        ";",
        "&",
        "\\",
        "`",
        "(",
        "x",
        "7",
        "\u{e9}",
        "\u{a0}",
        "\u{2026}",
        "[REDACTED]",
    ]
    .map(str::to_owned)
    .to_vec();
    for size in [8, 9, 13, 15, 16, 17, 19, 20, 21, 32, 39, 40, 41, 42, 64] {
        for set in [
            "a1b2c3d4e5f60789",
            "ABCDEF0123456789",
            "aB3dE6gH9jK2mN5p",
            "qwertyuiopasdfgh",
        ] {
            out.push(set.chars().cycle().take(size).collect());
        }
    }
    out
}

/// Each name and prefix of trusty-common's list with one letter replaced by each other one, before a
/// value of 24 characters.
fn variants() -> Vec<String> {
    let known = [
        "api_key",
        "apikey",
        "token",
        "secret",
        "password",
        "passwd",
        "auth",
        "bearer",
        "ghp_",
        "github_pat_",
        "glpat-",
        "sk-",
        "xoxb-",
        "AKIA",
    ];
    let mut out = Vec::new();
    for word in known {
        for (at, old) in word.char_indices().filter(|(_, c)| c.is_ascii_alphabetic()) {
            let first = if old.is_ascii_uppercase() { b'A' } else { b'a' };
            for letter in (first..first + 26).map(char::from) {
                let word = format!("{}{letter}{}", &word[..at], &word[at + 1..]);
                for sep in ["", "=", " "] {
                    out.push(format!("{word}{sep}a1b2c3d4e5f60789a1b2c3d4 ok"));
                }
            }
        }
    }
    out
}

/// Why: `secret_text::common` holds the rules of trusty-common's `scrub_secret_like` without calling
/// it, so the two must not drift. What: over the shared table, every piece with every separator and
/// piece, the variants of the known words, and 300000 texts of a fixed seed, the edits give that
/// function's own result.
/// Test: this one.
#[test]
fn common_finds_what_scrub_secret_like_replaces() {
    let mut cases = Vec::new();
    texts(&table(), &mut cases);
    assert!(cases.len() > 300, "{}", cases.len());
    cases.extend(variants());
    let pieces = pieces();
    for name in &pieces {
        for sep in [
            "", "=", ":", " ", " = \"", "\": \"", "' : '", "\" ", "\n", ": .", "==", "\t",
        ] {
            for value in &pieces {
                cases.push(format!("{name}{sep}{value}. ok"));
            }
        }
    }
    let mut seed: u64 = 99;
    let mut below = |n: usize| {
        seed = seed.wrapping_mul(6364136223846793005);
        seed = seed.wrapping_add(1442695040888963407);
        (seed >> 33) as usize % n
    };
    for _ in 0..300_000 {
        let count = 2 + below(12);
        cases.push(
            (0..count)
                .map(|_| pieces[below(pieces.len())].as_str())
                .collect(),
        );
    }
    let mut changed = 0;
    for text in &cases {
        let want = scrub_secret_like(text);
        assert_eq!(run(text, &[common]).0.out, want, "{text:?}");
        changed += usize::from(want != text.as_str());
    }
    assert!(changed > cases.len() / 10, "{changed} of {}", cases.len());
}

/// Test: this one, over the `json` and `urls` groups of the shared table.
#[test]
fn the_shared_text_table_gives_the_listed_bodies_and_urls() {
    let table = table();
    let mut answers = Vec::new();
    for (raw, want) in list(&table, "json").iter().map(pair) {
        answers.push((body(&raw), want));
    }
    for (raw, want) in list(&table, "urls").iter().map(pair) {
        answers.push((referer(&raw), want));
    }
    answers.retain(|(got, want)| got != want);
    assert!(answers.is_empty(), "{answers:#?}");
}

/// Why: a page controls this text, so no input may cost more than linear time. What: each hostile
/// 64 KiB text ends within a bound that a scan of its length squared (4 billion steps) misses, and
/// the dearest ones do at the 2 MiB of a whole body; the best of three runs counts, so a busy
/// machine does not fail it. Test: this one.
#[test]
fn hostile_texts_end_in_bounded_time() {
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
        "&",
        "&a",
        "://",
        "a://",
        "https://",
        "eyJ",
        "eyJaaaaa.",
        "ghp_",
        "sk-",
        "SG.",
        "npm_",
        "token",
        "token ",
        "token\"",
        "token:",
        "token=",
        "token=&",
        "token \"",
        "token \\\"",
        "token]",
        "key=",
        "key ",
        "Bearer ",
        "Basic '",
        "\n",
        " ",
        "token\n",
        "-----BEGIN ",
        concat!("-----BEGIN PRIV", "ATE KEY"),
        "-----END ",
        "a+",
        "a/",
        "aA",
        "…",
        "a-",
        "[REDACTED]",
        "aaaaaaaa-aaaa-",
        "token\\\"",
        "https://a/?",
        "https://a ",
        "a[a]",
        "Bearer token=",
        "Bearer token:",
        "key=key",
        "token\"a",
        "token='",
        "token=\"",
        "key=a://",
    ];
    let quick = |unit: &str, size: usize, bound: Duration| {
        for tail in ["", "!"] {
            let text = unit.repeat(size / unit.len()) + tail;
            let best = (0..3)
                .map(|_| {
                    let start = Instant::now();
                    std::hint::black_box(scrub_text(&text));
                    start.elapsed()
                })
                .find(|t| *t < bound);
            assert!(
                best.is_some(),
                "{unit:?} repeated to {size} took over {bound:?}"
            );
        }
    };
    for unit in units {
        quick(unit, 64 * 1024, Duration::from_secs(2));
    }
    for unit in ["4 ", "token ", "key ", "aA", "https://a "] {
        quick(unit, MAX, Duration::from_secs(20));
    }
}
