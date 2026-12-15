//! `live_views::csrf` unit tests (#12717 PR3b): every refusal of
//! `dashboard_secrets.refusal`, in its order, plus the token's life.

use super::{CSRF_HEADER, Csrf, MAX_BODY, ct_eq};

const PORT: u16 = 7788;
/// Request headers as `(name, value)` pairs.
type Headers = Vec<(String, String)>;
/// One refusal row: its name, the headers, the status and `code: message`.
type Row<'a> = (&'a str, Headers, u16, String);

const TOKEN: &str = "tok-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

fn names() -> Vec<String> {
    vec!["host-one.tail1234.example.net".to_owned()]
}

fn fixed(token: &str) -> Csrf {
    Csrf {
        token: Some(token.to_owned()),
    }
}

/// A well-formed loopback write with the token; `edit` changes its headers.
fn headers(edit: &dyn Fn(&mut Headers)) -> Headers {
    let mut h: Headers = [
        ("Host", format!("127.0.0.1:{PORT}")),
        ("Origin", format!("http://127.0.0.1:{PORT}")),
        ("Content-Type", "application/json".to_owned()),
        (CSRF_HEADER, TOKEN.to_owned()),
        ("Content-Length", "2".to_owned()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();
    edit(&mut h);
    h
}

fn set(h: &mut Headers, k: &str, v: Option<&str>) {
    h.retain(|(n, _)| !n.eq_ignore_ascii_case(k));
    if let Some(v) = v {
        h.push((k.to_owned(), v.to_owned()));
    }
}

fn run(c: &Csrf, method: &str, verb: &str, h: &[(String, String)]) -> Option<(u16, String)> {
    let header = |k: &str| {
        h.iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(k))
            .map(|(_, v)| v.clone())
    };
    c.refusal(method, verb, &header, PORT, &names())
        .map(|(s, code, msg)| (s, format!("{code}: {msg}")))
}

fn want(status: u16, text: &str) -> Option<(u16, String)> {
    Some((status, text.to_owned()))
}

/// Each row breaks one check on a request that passes the ones before it,
/// so the answer is the first failed check in the Python order.
#[test]
fn refusal_matches_the_python_order() {
    let c = fixed(TOKEN);
    let ok = headers(&|_| {});
    assert_eq!(run(&c, "POST", "list", &ok), None, "a well-formed write");
    assert_eq!(
        run(&c, "GET", "nope", &[]),
        want(405, "method_not_allowed: POST only")
    );
    assert_eq!(
        run(&c, "POST", "", &[]),
        want(404, "not_found: no such path")
    );
    let deny = "permission_denied: ";
    let rows: Vec<Row<'_>> = vec![
        (
            "no Origin",
            headers(&|h| set(h, "Origin", None)),
            403,
            format!("{deny}Origin required"),
        ),
        (
            "empty Origin",
            headers(&|h| set(h, "Origin", Some(""))),
            403,
            format!("{deny}Origin required"),
        ),
        (
            "another port's Origin (the Python 7890)",
            headers(&|h| set(h, "Origin", Some("http://127.0.0.1:7890"))),
            403,
            format!("{deny}origin not allowed"),
        ),
        (
            "a foreign Host",
            headers(&|h| set(h, "Host", Some("evil.example:7788"))),
            403,
            format!("{deny}origin not allowed"),
        ),
        (
            "tailnet Host, loopback Origin",
            headers(&|h| set(h, "Host", Some("host-one.tail1234.example.net"))),
            403,
            format!("{deny}plain http is accepted on loopback only"),
        ),
        (
            "loopback Host, tailnet Origin",
            headers(&|h| set(h, "Origin", Some("https://host-one.tail1234.example.net"))),
            403,
            format!("{deny}plain http is accepted on loopback only"),
        ),
        (
            "text/plain body",
            headers(&|h| set(h, "Content-Type", Some("text/plain"))),
            415,
            "unsupported_media_type: Content-Type must be application/json".to_owned(),
        ),
        (
            "no token",
            headers(&|h| set(h, CSRF_HEADER, None)),
            403,
            format!("{deny}CSRF token missing or stale; reload the page"),
        ),
        (
            "a stale token",
            headers(&|h| set(h, CSRF_HEADER, Some("tok-stale"))),
            403,
            format!("{deny}CSRF token missing or stale; reload the page"),
        ),
        (
            "a bad Content-Length",
            headers(&|h| set(h, "Content-Length", Some("2x"))),
            413,
            format!("too_large: body over {MAX_BODY} bytes or bad Content-Length"),
        ),
    ];
    for (name, h, status, text) in rows {
        assert_eq!(run(&c, "POST", "list", &h), want(status, &text), "{name}");
    }
    let tailnet = headers(&|h| {
        set(h, "Host", Some("host-one.tail1234.example.net"));
        set(h, "Origin", Some("https://host-one.tail1234.example.net"));
    });
    assert_eq!(
        run(&c, "POST", "list", &tailnet),
        None,
        "the tailnet origin"
    );
    let upper = headers(&|h| set(h, "Content-Type", Some("Application/JSON; charset=utf-8")));
    assert_eq!(run(&c, "POST", "list", &upper), None, "Content-Type case");
}

/// `session` skips only the token; every other verb needs it, and an empty
/// token never matches an empty header.
#[test]
fn the_token_is_checked_for_every_verb_but_session() {
    let c = fixed(TOKEN);
    let none = headers(&|h| set(h, CSRF_HEADER, None));
    assert_eq!(run(&c, "POST", "session", &none), None);
    let stale = "permission_denied: CSRF token missing or stale; reload the page";
    for verb in ["list", "set", "paste_commit"] {
        assert_eq!(run(&c, "POST", verb, &none), want(403, stale), "{verb}");
    }
    let empty = fixed("");
    let blank = headers(&|h| set(h, CSRF_HEADER, Some("")));
    assert_eq!(run(&empty, "POST", "list", &blank), want(403, stale));
    assert_eq!(run(&empty, "POST", "list", &none), want(403, stale));
}

#[test]
fn content_length_must_be_digits_within_the_cap() {
    let c = fixed(TOKEN);
    let big = format!("{}", MAX_BODY + 1);
    let cap = MAX_BODY.to_string();
    for (cl, admitted) in [
        (Some(""), true),
        (None, true),
        (Some(" 12 "), true),
        (Some(cap.as_str()), true),
        (Some(big.as_str()), false),
        (Some("-1"), false),
        (Some("  "), false),
        (Some("99999999999999999999999"), false),
    ] {
        let h = headers(&|h| set(h, "Content-Length", cl));
        assert_eq!(run(&c, "POST", "list", &h).is_none(), admitted, "{cl:?}");
    }
}

/// Two instances hold different tokens; each admits only its own.
#[test]
fn two_instances_have_different_tokens() {
    let (a, b) = (Csrf::generate(), Csrf::generate());
    let (ta, tb) = (
        a.token().expect("a token").to_owned(),
        b.token().expect("b token").to_owned(),
    );
    assert_ne!(ta, tb);
    assert_eq!(ta.len(), 43, "token_urlsafe(32) is 43 characters");
    assert!(
        ta.bytes()
            .all(|x| x.is_ascii_alphanumeric() || x == b'-' || x == b'_')
    );
    let own = headers(&|h| set(h, CSRF_HEADER, Some(ta.as_str())));
    assert_eq!(run(&a, "POST", "list", &own), None);
    assert_eq!(
        run(&b, "POST", "list", &own).map(|r| r.0),
        Some(403),
        "another instance's token"
    );
}

/// A token that could not be made refuses every write, `session` too.
#[test]
fn a_failed_token_refuses_every_write() {
    let c = Csrf::from_fill(|_| Err(std::io::Error::other("no entropy")));
    assert_eq!(c.token(), None);
    let h = headers(&|_| {});
    let msg = "permission_denied: CSRF token unavailable; restart the dashboard";
    for verb in ["session", "list"] {
        assert_eq!(run(&c, "POST", verb, &h), want(403, msg), "{verb}");
    }
}

#[test]
fn ct_eq_needs_equal_length_and_bytes() {
    assert!(ct_eq(b"abc", b"abc"));
    assert!(!ct_eq(b"abc", b"abd"));
    assert!(!ct_eq(b"abc", b"ab"));
    assert!(ct_eq(b"", b""), "the guard refuses an empty token itself");
}
