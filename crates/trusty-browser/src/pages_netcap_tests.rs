//! Unit tests of `page_capture_network` (#13580): settings, the broker's own
//! redaction pass, the capture file and its fail-closed writer.

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use super::*;
use crate::pages;
use crate::pages_netcap_file::{Sink, resolve};
use crate::pages_netcap_names::{Class, class, plain};
use crate::pages_netcap_redact::{
    Body, Counts, Limits, MASK, header_denied, redact_body, redact_url, scrub_text,
};
use crate::pages_netcap_scan::json_mime;

const CANARY: &str = "CANARY-13580-x7Q";

fn request(extra: &str) -> Json {
    let text = format!(r#"{{"op":"page_capture_network","lease":"L1"{extra}}}"#);
    Json::parse(text.as_bytes()).expect("json")
}

fn field_of(r: &Refusal) -> Option<&str> {
    r.details
        .iter()
        .find(|(k, _)| k == "field")
        .and_then(|(_, v)| v.as_str())
}

/// A private directory for capture files (0700).
fn private() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).expect("chmod");
    dir
}

/// One worker entry with the canary in a request header, a response
/// Set-Cookie, a query value, a nested JSON body key and a form body; nothing
/// redacted. Both bodies are JSON (#13580 R1: no other body is kept).
fn raw_entry() -> Json {
    let text = format!(
        r#"{{"target":"iframe","method":"POST","url":"https://api.example.test/v1/plan?token={CANARY}&hotel=42",
        "resource_type":"XHR","status":200,"status_text":"OK","mime_type":"application/json",
        "request_headers":{{"Authorization":"Bearer {CANARY}","X-CSRF-Token":"{CANARY}","Content-Type":"application/json",
          "Referer":"https://app.example.test/p?session={CANARY}"}},
        "response_headers":{{"Set-Cookie":"sid={CANARY}; HttpOnly","Content-Type":"application/json"}},
        "request_body":"{{\"user\":{{\"profile\":{{\"api_token\":\"{CANARY}\",\"name\":\"ok\"}}}},\"list\":[{{\"Password\":\"{CANARY}\"}}]}}",
        "response_body":"{{\"session_id\":\"{CANARY}\",\"page\":2}}",
        "body_skipped":null,"body_truncated":false,"encoded_bytes":120,"started_ms":12.5,"duration_ms":40.25,"failed":null}}"#
    );
    Json::parse(text.as_bytes()).expect("entry")
}

fn limits(bodies: bool) -> Limits {
    Limits {
        trace: "t-1".to_owned(),
        bodies,
        url_filter: Some("/v1/".to_owned()),
        max_body: MAX_BODY_BYTES as usize,
        masks: Arc::default(),
    }
}

/// #13580: `include_bodies` without `url_filter` is refused naming the field,
/// as is every out-of-range or code-like setting; `reload` defaults off.
#[test]
fn capture_settings_are_data_only_and_bodies_need_a_filter() {
    for ok in [
        "",
        r#","window_ms":60000,"until":"window","reload":true"#,
        r#","include_bodies":true,"url_filter":"/api/","max_body_bytes":1024"#,
        r#","out_path":"/tmp/x.jsonl","trace_id":"run-1.a_b""#,
    ] {
        assert_eq!(pages::validate(&request(ok)), Ok(OP), "{ok}");
    }
    let refused = pages::validate(&request(r#","include_bodies":true"#)).expect_err("no filter");
    assert_eq!(refused.code, "InvalidRequest");
    assert_eq!(field_of(&refused), Some("url_filter"));
    for (extra, field) in [
        (r#","window_ms":60001"#, "window_ms"),
        (r#","window_ms":-1"#, "window_ms"),
        (r#","until":"forever""#, "until"),
        (r#","include_bodies":"yes""#, "include_bodies"),
        (r#","url_filter":"""#, "url_filter"),
        (r#","max_body_bytes":2097153"#, "max_body_bytes"),
        (r#","max_body_bytes":0"#, "max_body_bytes"),
        (r#","out_path":"relative.jsonl""#, "out_path"),
        (r#","out_path":"/tmp/x.txt""#, "out_path"),
        (r#","trace_id":"../etc""#, "trace_id"),
        (r#","reload":1"#, "reload"),
    ] {
        let r = pages::validate(&request(extra)).expect_err(extra);
        assert_eq!(field_of(&r), Some(field), "{extra}");
    }
    for unknown in [r#","script":"x""#, r#","headers":true"#] {
        assert!(pages::validate(&request(unknown)).is_err(), "{unknown}");
    }
    let reload = defaults().into_iter().find(|(k, _)| *k == "reload");
    assert_eq!(reload.map(|(_, v)| v), Some(Json::Bool(false)));
}

/// #13580: the broker's pass alone (the worker sent nothing redacted) keeps
/// the canary out of the written file and counts every kind of redaction; the
/// file is 0600 and the summary carries only the contract's keys.
#[test]
fn the_broker_pass_alone_strips_a_canary_from_every_place() {
    let dir = private();
    let path = dir.path().join("cap.jsonl");
    let mut capture = Capture::create(&path, limits(true)).expect("create");
    let batch = Json::object([("entries", Json::Array(vec![raw_entry()]))]);
    capture.take(&batch).expect("take");
    let summary = capture.finish(false).expect("finish");
    let text = fs::read_to_string(&path).expect("read");
    assert!(!text.contains(CANARY), "canary written");
    assert!(text.contains("hotel=42"), "an ordinary query value is kept");
    assert!(
        text.contains(r#"\"name\":\"ok\""#),
        "ordinary JSON values are kept"
    );
    let mode = fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let keys: Vec<&str> = match &summary {
        Json::Object(pairs) => pairs.iter().map(|(k, _)| k.as_str()).collect(),
        _ => Vec::new(),
    };
    assert_eq!(
        keys,
        ["ok", "path", "entries", "bytes", "truncated", "redactions"]
    );
    let count = |k: &str| match summary.get("redactions").and_then(|r| r.get(k)) {
        Some(Json::Int(n)) => *n,
        _ => -1,
    };
    assert!(count("headers") >= 3, "{summary:?}");
    assert!(count("query") >= 2, "{summary:?}");
    assert!(count("body_keys") >= 3, "{summary:?}");
    assert_eq!(summary.get("entries"), Some(&Json::Int(1)));
    let summary_text = summary.dumps(false).expect("dumps");
    assert!(
        !summary_text.contains("api.example.test"),
        "no URL in the result"
    );
}

/// #13580: an entry outside `url_filter`, and bodies when `include_bodies` is
/// off, never reach the file even when the worker sent them.
#[test]
fn the_broker_drops_what_the_request_did_not_ask_for() {
    let dir = private();
    let path = dir.path().join("cap.jsonl");
    let mut capture = Capture::create(&path, limits(false)).expect("create");
    let mut other = raw_entry();
    other.insert("url", Json::from("https://cdn.example.test/app.js"));
    let batch = Json::object([("entries", Json::Array(vec![raw_entry(), other]))]);
    capture.take(&batch).expect("take");
    capture.finish(false).expect("finish");
    let text = fs::read_to_string(&path).expect("read");
    assert_eq!(text.lines().count(), 1, "{text}");
    assert!(!text.contains("cdn.example.test"));
    assert!(text.contains(r#""request_body":null"#), "{text}");
    assert!(text.contains(r#""response_body":null"#), "{text}");
}

/// #13580 Fail-Open Check: a malformed entry is an error and leaves no file.
/// Were the error downgraded to a warning, the file would stay and this fails.
#[test]
fn a_redaction_error_leaves_no_file() {
    let dir = private();
    let path = dir.path().join("cap.jsonl");
    let mut capture = Capture::create(&path, limits(true)).expect("create");
    let good = Json::object([("entries", Json::Array(vec![raw_entry()]))]);
    capture.take(&good).expect("take");
    let mut bad = raw_entry();
    bad.insert("request_headers", Json::from("Authorization: x"));
    let batch = Json::object([("entries", Json::Array(vec![bad]))]);
    let err = capture.take(&batch).expect_err("malformed entry");
    assert_eq!(err.code, "BrowserRefused");
    drop(capture);
    assert!(!path.exists(), "a partial file was left behind");
}

struct Failing;

impl io::Write for Failing {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::Error::other("disk full"))
    }
    fn flush(&mut self) -> io::Result<()> {
        Err(io::Error::other("disk full"))
    }
}

/// #13580 Fail-Open Check: a write error is `CaptureWriteFailed` and removes
/// the partial file; it is never a warning beside a success.
#[test]
fn a_write_error_removes_the_partial_file() {
    let dir = private();
    let path = dir.path().join("cap.jsonl");
    let mut sink = Sink::create(&path).expect("create");
    assert!(path.exists());
    sink.replace_writer(Box::new(Failing));
    let line = Json::object([("a", Json::Int(1))]);
    let err = sink.push(&line).expect_err("write fails");
    assert_eq!(err.code, CAPTURE_WRITE_FAILED);
    drop(sink);
    assert!(!path.exists(), "a partial file was left behind");
}

/// #13580: the file is created 0600 and never over an existing file, a
/// symlink, or a directory open to others.
#[test]
fn the_capture_file_is_private_and_never_overwrites() {
    let dir = private();
    let path = dir.path().join("cap.jsonl");
    fs::write(&path, b"keep").expect("write");
    assert_eq!(
        Sink::create(&path).err().map(|r| r.code),
        Some("InvalidRequest".into())
    );
    assert_eq!(fs::read(&path).expect("read"), b"keep");
    let link = dir.path().join("link.jsonl");
    std::os::unix::fs::symlink(dir.path().join("target.jsonl"), &link).expect("symlink");
    assert!(Sink::create(&link).is_err(), "followed a symlink");
    assert!(!dir.path().join("target.jsonl").exists());
    let real = dir.path().join("real");
    fs::create_dir(&real).expect("mkdir");
    fs::set_permissions(&real, fs::Permissions::from_mode(0o700)).expect("chmod");
    let through = dir.path().join("via");
    std::os::unix::fs::symlink(&real, &through).expect("symlink");
    let via = through.join("cap.jsonl");
    assert!(resolve(Some(via.to_str().expect("utf-8")), "t", None).is_err());
    let open = dir.path().join("open");
    fs::create_dir(&open).expect("mkdir");
    fs::set_permissions(&open, fs::Permissions::from_mode(0o755)).expect("chmod");
    let wide = open.join("cap.jsonl");
    assert!(resolve(Some(wide.to_str().expect("utf-8")), "t", None).is_err());
    let fine = real.join("cap.jsonl");
    let got = resolve(Some(fine.to_str().expect("utf-8")), "t", None).expect("resolve");
    let sink = Sink::create(&got).expect("create");
    let mode = fs::metadata(&got).expect("meta").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    sink.finish().expect("finish");
}

/// #13580: without `out_path` the file is `<home>/.trusty-tools/trusty-browser/captures/<trace>.jsonl`,
/// in a directory created 0700.
#[test]
fn the_default_path_is_under_a_private_captures_directory() {
    let home = private();
    let got = resolve(None, "trace-1", Some(home.path())).expect("resolve");
    let want = home
        .path()
        .join(".trusty-tools/trusty-browser/captures/trace-1.jsonl");
    assert_eq!(got, want);
    let parent = got.parent().unwrap_or(Path::new("/"));
    let mode = fs::metadata(parent).expect("meta").permissions().mode() & 0o777;
    assert_eq!(mode, 0o700);
}

/// #13580: the header denylist is case-insensitive and names-based.
#[test]
fn header_denylist_matches_names_case_insensitively() {
    for name in [
        "Authorization",
        "proxy-authorization",
        "COOKIE",
        "Set-Cookie",
        "X-Api-Key",
        "x-amz-security-token",
        "X-XSRF-TOKEN",
        "x-csrftoken",
        "X-Client-Secret",
        "x-session-id",
        "X-Auth-User",
    ] {
        assert!(header_denied(name), "{name}");
    }
    for name in ["Accept", "Content-Type", "Cache-Control", "User-Agent"] {
        assert!(!header_denied(name), "{name}");
    }
}

/// #13580 R6: a secret-named query value is masked and an ordinary one kept;
/// user info and the fragment are dropped.
#[test]
fn secret_query_values_are_masked_and_others_kept() {
    let mut c = Counts::default();
    let url = format!("https://u:{CANARY}@h.test/a/b?x=1&token={CANARY}&flag#{CANARY}");
    let got = redact_url(&url, &mut c);
    assert_eq!(got, format!("https://h.test/a/b?x=1&token={MASK}&flag"));
    assert_eq!(c.query, 3);
}

/// #13580: the broker waits out the capture window plus its slack, for this op only.
#[test]
fn extra_wait_covers_the_capture_window() {
    let args = [("window_ms", Json::Int(5000))];
    assert_eq!(extra_wait(OP, &args), 5.0 + SLACK_S);
    assert_eq!(extra_wait("page_read", &args), 0.0);
    assert_eq!(
        extra_wait(OP, &[("window_ms", Json::Int(999_999))]),
        60.0 + SLACK_S
    );
}

// #13580 review round: each test below names the review item it closes and
// leaked through 9aae907951's broker pass.

const JWT: &str = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2lnbmF0dXJl";

/// `raw_entry` with `fields` replaced, written alone through the broker pass;
/// returns the file's text.
fn written(fields: Vec<(&str, Json)>) -> String {
    let dir = private();
    let path = dir.path().join("cap.jsonl");
    let mut capture = Capture::create(&path, limits(true)).expect("create");
    let mut raw = raw_entry();
    for (k, v) in fields {
        raw.insert(k, v);
    }
    capture
        .take(&Json::object([("entries", Json::Array(vec![raw]))]))
        .expect("take");
    capture.finish(false).expect("finish");
    fs::read_to_string(&path).expect("read")
}

fn headers(pairs: &[(&str, &str)]) -> Json {
    Json::object(pairs.iter().map(|(k, v)| (*k, Json::from(*v))))
}

fn leaks(text: &str, secrets: &[&str]) -> Vec<String> {
    secrets
        .iter()
        .filter(|s| text.contains(**s))
        .map(|s| (*s).to_owned())
        .collect()
}

/// S1: short secret keys (access, refresh, jwt, sid, pwd, pass, code,
/// code_verifier, assertion, signature, sig, key, otp) are masked, and a
/// JWT-shaped value is masked under any key, in a header and a URL path.
/// #13580 R6: `code` and `key` carry opaque values here; a plain word under
/// them is kept (`weak_names_keep_plain_words_and_mask_opaque_values`).
#[test]
fn short_secret_keys_and_jwt_values_are_masked() {
    // #13580: built at runtime so no key-shaped `"key":"…"` literal lands in the source.
    let opaque = ["ky", "13580+Zx9"].join("/");
    let body = format!(
        r#"{{"access":"{JWT}","refresh":"rf-13580","jwt":"jw-13580","sid":"S3SSabc","pwd":"hunter2","pass":"ps-13580","code":"SplxlOBeZQQYbYS6WxSbIA-13580","code_verifier":"cv-13580","assertion":"as-13580","signature":"sg-13580","sig":"sh-13580","key":"{opaque}","otp":"otp-13580","note":"see {JWT} here","keep":"v"}}"#
    );
    let text = written(vec![
        ("request_body", Json::from(body.as_str())),
        (
            "response_body",
            Json::from(format!("\"token is {JWT}\"").as_str()),
        ),
        (
            "request_headers",
            headers(&[("X-Note", JWT), ("Content-Type", "application/json")]),
        ),
        (
            "url",
            Json::from(format!("https://api.example.test/v1/u/{JWT}/x").as_str()),
        ),
    ]);
    let found = leaks(
        &text,
        &[
            "eyJ",
            "rf-13580",
            "jw-13580",
            "S3SSabc",
            "hunter2",
            "ps-13580",
            "SplxlOBeZQQYbYS6WxSbIA",
            "cv-13580",
            "as-13580",
            "sg-13580",
            "sh-13580",
            "ky/13580",
            "otp-13580",
        ],
    );
    assert!(found.is_empty(), "leaked {found:?}: {text}");
    assert!(text.contains(r#"\"keep\":\"v\""#), "{text}");
}

/// S3: header names carrying passw, jwt, key, signature, credential or bearer,
/// and `sec-websocket-protocol`, are denied; a JWT header value is masked.
#[test]
fn header_denylist_covers_password_jwt_key_signature_and_websocket() {
    for name in [
        "x-password",
        "cf-access-jwt-assertion",
        "x-access-key",
        "x-amz-signature",
        "X-Credential",
        "x-bearer",
        "Sec-WebSocket-Protocol",
    ] {
        assert!(header_denied(name), "{name}");
    }
    let text = written(vec![(
        "response_headers",
        headers(&[
            ("x-amzn-oidc-data", JWT),
            ("Sec-WebSocket-Protocol", "bearer, wsp-13580"),
        ]),
    )]);
    let found = leaks(&text, &["eyJ", "wsp-13580"]);
    assert!(found.is_empty(), "leaked {found:?}: {text}");
}

/// S4: the HTTP/2 `:path` pseudo-header is masked like the request URL.
#[test]
fn the_http2_path_pseudo_header_gets_url_masking() {
    let text = written(vec![(
        "request_headers",
        headers(&[(":path", "/v1/a?sid=abc123x13580&x=1")]),
    )]);
    assert!(!text.contains("abc123x13580"), "{text}");
    assert!(text.contains("/v1/a?sid=[REDACTED]"), "{text}");
}

/// S5: a URL inside a body string gets URL masking.
#[test]
fn url_strings_inside_bodies_get_url_masking() {
    let text = written(vec![
        (
            "response_body",
            Json::from(r#"{"next":"https://s3.test/o?X-Amz-Signature=sg1-13580&sig=sg2-13580"}"#),
        ),
        // #13580 R6: masked by its name, not for being a query value.
        (
            "request_body",
            Json::from(r#"{"see":"https://h.test/p?a=1&token=qv-13580 now"}"#),
        ),
    ]);
    let found = leaks(&text, &["sg1-13580", "sg2-13580", "qv-13580"]);
    assert!(found.is_empty(), "leaked {found:?}: {text}");
}

/// S6, #13580 R6: a secret `;name=value` path parameter, token-shaped path
/// segments (a JWT, or 32 or more base64url characters mixing upper, lower
/// and digits) and a bare token-shaped query word are masked; a slug, a 32-hex
/// ID and an ordinary parameter are kept.
#[test]
fn url_path_parameters_and_token_segments_are_masked() {
    let mut c = Counts::default();
    let url = format!(
        "https://h.test/app;jsessionid=ABC123DEF456;lang=en/best-hotels/0123456789abcdef0123456789abcdef/{JWT}/Zk3aBcD1234efgh5678ijkl9012mnopQR?aBcD1234efgh5678ijkl9012mnopQRST&flag"
    );
    let got = redact_url(&url, &mut c);
    let found = leaks(
        &got,
        &[
            "ABC123DEF456",
            "eyJ",
            "Zk3aBcD",
            "aBcD1234efgh5678ijkl9012mnopQRST",
        ],
    );
    assert!(found.is_empty(), "leaked {found:?}: {got}");
    assert!(
        got.contains(
            "/app;jsessionid=[REDACTED];lang=en/best-hotels/0123456789abcdef0123456789abcdef/"
        ),
        "{got}"
    );
    assert!(got.ends_with("&flag"), "{got}");
}

/// #13580 F2: a known-format credential (trusty-common's `scrub_secret_like`)
/// in a URL path or under a plain query name is masked in the entry's URL and
/// the URL headers.
#[test]
fn known_format_credentials_in_urls_are_masked() {
    // Built at runtime so no key-shaped literal lands in the source.
    let gh = format!("{}{}{}", "gh", "p_", "a1b2".repeat(9));
    let aws = format!("{}{}{}", "AK", "IA", "Q7".repeat(8));
    let path = format!("/v1/{gh}/x?k={aws}");
    let url = format!("https://a.com{path}");
    let text = written(vec![
        ("url", Json::from(url.as_str())),
        (
            "request_headers",
            headers(&[("Referer", url.as_str()), (":path", path.as_str())]),
        ),
        (
            "response_headers",
            headers(&[
                ("Location", url.as_str()),
                ("Content-Location", url.as_str()),
            ]),
        ),
    ]);
    let found = leaks(&text, &[gh.as_str(), aws.as_str()]);
    assert!(found.is_empty(), "leaked {found:?}: {text}");
    assert!(
        text.contains("https://a.com/v1/[REDACTED]/x?k=[REDACTED]"),
        "{text}"
    );
}

/// S10: a JSON-looking body that does not parse (cut short, an XSSI prefix
/// over broken JSON, or nested past the depth limit) is dropped and marked
/// `unparsed` by the broker pass alone, never scrubbed as text.
#[test]
fn an_unparsed_json_body_is_dropped_by_the_broker_pass_alone() {
    let deep = format!(
        "{}{{\"tokens\":[\"dp-13580\"]}}{}",
        "[".repeat(150),
        "]".repeat(150)
    );
    for (mime, body) in [
        (
            "application/json",
            r#"{"tokens":["tk-13580"],"auth":{"v":"av-13580"}"#.to_owned(),
        ),
        (
            "application/json",
            r#")]}'
{"auth":{"v":"xs-13580"}"#
                .to_owned(),
        ),
        ("application/json", deep),
    ] {
        let text = written(vec![
            ("mime_type", Json::from(mime)),
            ("response_body", Json::from(body.as_str())),
        ]);
        let found = leaks(&text, &["tk-13580", "av-13580", "xs-13580", "dp-13580"]);
        assert!(found.is_empty(), "leaked {found:?}: {text}");
        assert!(text.contains(r#""response_body":null"#), "{text}");
        assert!(text.contains(r#""body_skipped":"unparsed""#), "{text}");
    }
}

/// C3: the file keeps at most 2000 entries and 20 MB; a push past either cap
/// writes nothing, and the summary reports `truncated` with the right counts.
#[test]
fn the_capture_caps_entries_and_bytes_and_reports_truncation() {
    let dir = private();
    let path = dir.path().join("many.jsonl");
    let mut capture = Capture::create(&path, limits(false)).expect("create");
    let mut small = raw_entry();
    small.insert("request_headers", Json::Null);
    small.insert("response_headers", Json::Null);
    let batch = Json::object([("entries", Json::Array(vec![small; MAX_ENTRIES + 1]))]);
    assert_eq!(capture.take(&batch).expect("take"), MAX_ENTRIES + 1);
    let summary = capture.finish(false).expect("finish");
    assert_eq!(summary.get("entries"), Some(&Json::Int(2000)));
    assert_eq!(summary.get("truncated"), Some(&Json::Bool(true)));
    assert_eq!(
        fs::read_to_string(&path).expect("read").lines().count(),
        2000
    );
    let big_path = dir.path().join("big.jsonl");
    let mut sink = Sink::create(&big_path).expect("create");
    let line = Json::object([("a", Json::Int(1))]);
    assert_eq!(sink.push(&line), Ok(true));
    let huge = Json::object([("b", Json::from("x".repeat(20 * 1024 * 1024).as_str()))]);
    assert_eq!(sink.push(&huge), Ok(false));
    assert_eq!(
        sink.push(&line),
        Ok(false),
        "a full file takes nothing more"
    );
    assert_eq!(sink.finish(), Ok((8, 1, true)));
    assert_eq!(fs::read_to_string(&big_path).expect("read"), "{\"a\":1}\n");
}

// #13580 second round ("JSON bodies only"): each test below names the item it
// closes and failed against d5674b6397.

const MIB2: usize = 2 * 1024 * 1024;

/// R1: only `application/json` and `*/*+json` are kept, parameters allowed.
#[test]
fn only_json_bodies_are_kept() {
    for mime in [
        "application/json",
        "application/json; charset=utf-8",
        "application/vnd.api+json",
        "Application/Problem+JSON;charset=UTF-8",
    ] {
        assert!(json_mime(mime), "{mime}");
    }
    for mime in [
        "application/xml",
        "text/html",
        "application/x-www-form-urlencoded",
        "multipart/form-data; boundary=X",
        "text/plain",
        "text/json",
        "application/jsonp",
        "image/png",
        "",
        "application/+json",
    ] {
        assert!(!json_mime(mime), "{mime}");
    }
}

/// R1: an XML, form, multipart or HTML body is absent from the file and
/// marked `not_json` by the broker pass alone, whatever the worker sent.
#[test]
fn non_json_bodies_are_skipped_by_the_broker_pass_alone() {
    let multipart =
        "--XyZ\r\nContent-Disposition: form-data; name=\"password\"\r\n\r\nmp-13580\r\n--XyZ--\r\n";
    for (mime, body) in [
        (
            "application/xml",
            "<login><password>xml-13580</password></login>",
        ),
        (
            "application/x-www-form-urlencoded",
            "user=a&password=form-13580",
        ),
        ("multipart/form-data; boundary=XyZ", multipart),
        (
            "text/html",
            r#"<meta name="csrf-token" content="html-13580">"#,
        ),
    ] {
        let text = written(vec![
            ("request_headers", headers(&[("Content-Type", mime)])),
            ("request_body", Json::from(body)),
            ("mime_type", Json::from(mime)),
            ("response_body", Json::from(body)),
        ]);
        let found = leaks(
            &text,
            &["xml-13580", "form-13580", "mp-13580", "html-13580"],
        );
        assert!(found.is_empty(), "leaked {found:?}: {text}");
        assert!(text.contains(r#""request_body":null"#), "{text}");
        assert!(text.contains(r#""response_body":null"#), "{text}");
        assert!(text.contains(r#""body_skipped":"not_json""#), "{text}");
    }
}

/// The bound on one scan of a 2 MiB body: 8x the slowest loaded CI scan
/// (1.194 s). A scan that re-reads the run from each `eyJ` reads about 7e11
/// bytes, over 12 minutes at 1 ns a byte, so it still fails.
const SCAN_LIMIT: std::time::Duration = std::time::Duration::from_secs(10);

/// R2: a body of `eyJ` repeated to the 2 MiB cap is redacted in linear time
/// (under [`SCAN_LIMIT`]), as a JSON string and as raw header-shaped text.
#[test]
fn a_repeated_jwt_prefix_body_is_redacted_in_linear_time() {
    let run = "eyJ".repeat((MIB2 - 16) / 3);
    let body = format!(r#"{{"v":"{run}"}}"#);
    let started = std::time::Instant::now();
    let got = redact_body(&body, "application/json", MIB2, &mut Counts::default());
    let json = started.elapsed();
    assert!(matches!(got, Ok(Body::Kept(ref k)) if k.len() == body.len()));
    let started = std::time::Instant::now();
    let _ = scrub_text(&run);
    let text = started.elapsed();
    assert!(
        json < SCAN_LIMIT && text < SCAN_LIMIT,
        "json {json:?}, text {text:?}"
    );
}

/// R3: names are compared lowercased without separators; short names match
/// only as the whole name or its first or last segment.
#[test]
fn secret_names_are_normalized_and_short_names_match_whole_segments() {
    for name in [
        "sess",
        "sessid",
        "PHPSESSID",
        "connect.sid",
        "ticket",
        "passphrase",
        "privateKey",
        "private-key",
        "saml",
        "SAMLResponse",
        "RelayState",
        "bearer",
        "otp",
        "totp",
        "mfa",
        "hmac",
        "psk",
        "pw",
        "pswd",
        "pword",
        "pin",
        "tkn",
        "user_pin",
        "pin_code",
        "userPin",
        "api.key",
        "Api-Key",
        "x_pw",
        "access_token",
    ] {
        assert_eq!(class(name), Some(Class::Strong), "{name}");
    }
    for name in [
        "opinion", "spinner", "keyboard", "shipping", "hotelId", "stayDate", "currency", "monkey",
        "passport", "barcode",
    ] {
        assert_eq!(class(name), None, "{name}");
    }
    for name in [
        "x-sid",
        "x-otp",
        "x-pw",
        "x-pass",
        "x-pwd",
        "x-ticket",
        "x-sso",
        "x-tkn",
        "X-Access-Key",
    ] {
        assert!(header_denied(name), "{name}");
    }
    for name in [
        "Accept",
        "Access-Control-Allow-Origin",
        "x-keyboard-layout",
        "x-opinion",
    ] {
        assert!(!header_denied(name), "{name}");
    }
    let url = "https://h.test/a?user%5Fpin=1234&pin%2Dcode=99&opinion=good";
    let got = redact_url(url, &mut Counts::default());
    assert_eq!(
        got,
        "https://h.test/a?user%5Fpin=[REDACTED]&pin%2Dcode=[REDACTED]&opinion=good"
    );
}

/// #14496: `tests/fixtures/capture_names.json` gives the answer for each name, body, URL and
/// text; `tests/js/netcapture.test.mjs` reads the same table, so the two passes agree.
#[test]
fn the_shared_name_table_gives_the_listed_answers() {
    let table = Json::parse(include_bytes!("../tests/fixtures/capture_names.json")).expect("table");
    let rows = |key: &str| -> Vec<Vec<Json>> {
        let Some(Json::Array(rows)) = table.get(key) else {
            panic!("no {key}");
        };
        let row = |r: &Json| match r {
            Json::Array(cells) => cells.clone(),
            _ => panic!("a row of {key} is no array"),
        };
        assert!(!rows.is_empty(), "{key} is empty");
        rows.iter().map(row).collect()
    };
    let body = |text: &str| {
        let got = redact_body(text, "application/json", MIB2, &mut Counts::default());
        match got {
            Ok(Body::Kept(out)) => out,
            other => panic!("{text}: {other:?}"),
        }
    };
    for row in rows("names") {
        let name = row[0].as_str().expect("name");
        let strong = row[2].as_str() == Some("strong");
        let json = |value: Json| {
            let inner = Json::object([(name, value)]);
            let whole = match row[1].as_str() {
                Some(parent) => Json::object([(parent, inner)]),
                None => inner,
            };
            whole.dumps(false).expect("dumps")
        };
        let want = json(if strong {
            Json::from(MASK)
        } else {
            Json::Int(12)
        });
        assert_eq!(body(&json(Json::Int(12))), want);
        if row[1] != Json::Null {
            continue;
        }
        let cls = match class(name) {
            Some(Class::Strong) => Some("strong"),
            Some(Class::Weak) => Some("weak"),
            None => None,
        };
        assert_eq!(cls, row[2].as_str(), "{name}");
        assert_eq!(header_denied(name), strong, "{name}");
    }
    for row in rows("json") {
        let (sent, want) = (row[0].as_str().expect("sent"), row[1].as_str());
        assert_eq!(Some(body(sent).as_str()), want, "{sent}");
    }
    for row in rows("urls") {
        let (sent, want) = (row[0].as_str().expect("sent"), row[1].as_str());
        let got = redact_url(sent, &mut Counts::default());
        assert_eq!(Some(got.as_str()), want, "{sent}");
    }
    for row in rows("text") {
        let (sent, want) = (row[0].as_str().expect("sent"), row[1].as_str());
        assert_eq!(Some(scrub_text(sent).0.as_str()), want, "{sent}");
    }
}

/// R6: `key`, `code` and `access` keep a plain word and mask an opaque value.
#[test]
fn weak_names_keep_plain_words_and_mask_opaque_values() {
    assert_eq!(class("code"), Some(Class::Weak));
    for v in ["USD", "public", "read", "RACK", "KNG1"] {
        assert!(plain(v), "{v}");
    }
    for v in ["SplxlOBeZQQYbYS6WxSbIA", "483920", "a/b", ""] {
        assert!(!plain(v), "{v}");
    }
    let body =
        r#"{"key":"read","code":"SplxlOBeZQQYbYS6WxSbIA","access":"Zx9-41aa/77","rateCode":"BAR"}"#;
    let got = redact_body(body, "application/json", MIB2, &mut Counts::default());
    assert_eq!(
        got,
        Ok(Body::Kept(
            r#"{"key":"read","code":"[REDACTED]","access":"[REDACTED]","rateCode":"BAR"}"#
                .to_owned()
        ))
    );
    let (text, _) = scrub_text("code=RACK&code=SplxlOBeZQQYbYS6WxSbIA");
    assert_eq!(text, "code=RACK&code=[REDACTED]");
}

/// R4: a pair object's value field beside a secret name field (any case), the
/// second of a `[name, value]` array, and secrets inside a JSON string are masked.
#[test]
fn name_value_pairs_and_nested_json_strings_are_masked() {
    let inner = r#"{"auth":{"password":"in-13580"},"rows":[1,2]}"#;
    let body = format!(
        r#"{{"list":[{{"Name":"session","Value":"nv-13580"}},{{"field":"PIN","val":"fv-13580"}},{{"label":"x-otp","data":"lv-13580"}},{{"k":"theme","v":"dark"}}],"pairs":[["password","ar-13580"],["lang","en"]],"cookies":[{{"key":"sid","content":"kv-13580"}}],"state":{},"note":"[not json"}}"#,
        Json::from(inner).dumps(false).expect("dumps")
    );
    let text = written(vec![("request_body", Json::from(body.as_str()))]);
    let found = leaks(
        &text,
        &[
            "nv-13580", "fv-13580", "lv-13580", "ar-13580", "kv-13580", "in-13580",
        ],
    );
    assert!(found.is_empty(), "leaked {found:?}: {text}");
    for kept in [
        r#"\"v\":\"dark\""#,
        r#"[\"lang\",\"en\"]"#,
        r#"\"note\":\"[not json\""#,
        r#"\\\"rows\\\":[1,2]"#,
    ] {
        assert!(text.contains(kept), "{kept}: {text}");
    }
}

/// R5: a JSON body is masked whole first, then dropped as `too_large`
/// (truncated) past `max_body_bytes`, never cut; a 2 MiB body is kept whole.
#[test]
fn a_json_body_over_the_cap_is_dropped_whole_after_masking() {
    let mut c = Counts::default();
    let over = format!(r#"{{"token":"t","pad":"{}"}}"#, "z".repeat(100));
    assert_eq!(
        redact_body(&over, "application/json", 60, &mut c),
        Ok(Body::Skipped("too_large"))
    );
    assert_eq!(
        c.body_keys, 1,
        "the body was not masked before the size check"
    );
    let fits = format!(r#"{{"rows":"{}"}}"#, "x".repeat(MIB2 - 11));
    assert_eq!(fits.len(), MIB2);
    let text = written(vec![("response_body", Json::from(fits.as_str()))]);
    assert!(
        text.contains(&"x".repeat(MIB2 - 11)),
        "a 2 MiB body was not kept"
    );
    let big = format!(r#"{{"rows":"{}"}}"#, "y".repeat(MIB2));
    let text = written(vec![("response_body", Json::from(big.as_str()))]);
    assert!(
        text.contains(r#""response_body":null"#),
        "over-cap body kept"
    );
    assert!(text.contains(r#""body_skipped":"too_large""#));
    assert!(text.contains(r#""body_truncated":true"#));
}

/// R6: the consumer's hotel payload, GraphQL request and ID-bearing URL keep
/// every non-secret value byte-for-byte; the GraphQL `token` is masked.
#[test]
fn a_hotel_payload_survives_byte_for_byte() {
    let hotel = r#"{"hotelIds":[101,102],"stayDate":"2026-12-20","currency":"USD","access":"public","code":"RACK","rooms":[{"id":"3f2b9c1e-8d4a-4f6b-9a2e-1c5d7e9f0a1b","rate":189.0}]}"#;
    let mut c = Counts::default();
    assert_eq!(
        redact_body(hotel, "application/json", MIB2, &mut c),
        Ok(Body::Kept(hotel.to_owned()))
    );
    let gql = r#"{"operationName":"Rates","query":"query Rates($hotelId: ID!) { rates }","variables":{"hotelId":"H101","from":"2026-12-01","to":"2026-12-31","token":"T-SECRET"}}"#;
    assert_eq!(
        redact_body(gql, "application/json", MIB2, &mut c),
        Ok(Body::Kept(gql.replace("\"T-SECRET\"", "\"[REDACTED]\"")))
    );
    for url in [
        "https://pms.example.test/api/hotels/101/rates/3f2b9c1e-8d4a-4f6b-9a2e-1c5d7e9f0a1b?date=2026-12-20",
        "https://h.test/commit/0123456789abcdef0123456789abcdef01234567/rooms;floor=3?page=2&sort=rate",
    ] {
        assert_eq!(redact_url(url, &mut c), url);
    }
}

/// R8: `token:` with the value on the next line is masked by the broker pass
/// alone, and a value already masked is left as it is.
#[test]
fn a_keyed_secret_after_a_newline_is_masked_by_the_broker() {
    let text = written(vec![(
        "request_headers",
        headers(&[
            ("X-Note", "token:\nTV-13580"),
            ("X-Other", "password=[REDACTED]&n=1"),
        ]),
    )]);
    assert!(!text.contains("TV-13580"), "{text}");
    assert!(
        text.contains(r#""X-Other":"password=[REDACTED]&n=1""#),
        "{text}"
    );
    assert_eq!(
        scrub_text(&format!("password={JWT}")).0,
        "password=[REDACTED]"
    );
}

/// R5: an entry over one native frame arrives as `part` slices and is written
/// whole; a part that does not advance, or changes its total, is refused.
#[test]
fn an_entry_larger_than_a_frame_arrives_in_parts() {
    let mut whole = raw_entry();
    let body = format!(r#"{{"rows":"{}"}}"#, "x".repeat(MIB2 - 11));
    whole.insert("response_body", Json::from(body.as_str()));
    let text = whole.dumps(false).expect("dumps");
    let mut parts = Parts::default();
    assert_eq!(
        parts.add(&Json::object([("entries", Json::Array(vec![]))])),
        Ok(None)
    );
    let mut got = None;
    let step = 300_000;
    for at in (0..text.len()).step_by(step) {
        let end = (at + step).min(text.len());
        let reply = Json::object([
            ("part", Json::from(&text[at..end])),
            ("part_end", Json::Int(end as i64)),
            ("part_total", Json::Int(text.len() as i64)),
        ]);
        match parts.add(&reply).expect("part") {
            Some(None) => assert!(end < text.len()),
            Some(Some(entry)) => got = Some(entry),
            None => panic!("a part was read as a batch"),
        }
    }
    let entry = got.expect("reassembled");
    let dir = private();
    let path = dir.path().join("cap.jsonl");
    let mut capture = Capture::create(&path, limits(true)).expect("create");
    capture
        .take(&Json::object([("entries", Json::Array(vec![entry]))]))
        .expect("take");
    capture.finish(false).expect("finish");
    let file = fs::read_to_string(&path).expect("read");
    assert!(
        file.contains(&"x".repeat(MIB2 - 11)),
        "the body was not kept whole"
    );
    let part = |end: i64, total: i64| {
        Json::object([
            ("part", Json::from("{")),
            ("part_end", Json::Int(end)),
            ("part_total", Json::Int(total)),
        ])
    };
    // #13580 F1: a non-final part advances by at least MIN_PART.
    let (end, total) = (MIN_PART, 4 * MIN_PART);
    let mut bad = Parts::default();
    assert!(bad.add(&part(end, total)).is_ok());
    assert!(
        bad.add(&part(end, total)).is_err(),
        "a part that did not advance"
    );
    let mut bad = Parts::default();
    assert!(bad.add(&part(end, total)).is_ok());
    assert!(
        bad.add(&part(2 * end, total + 1)).is_err(),
        "a part that changed its total"
    );
}

/// #13580 F1: a worker that answers an empty part, a one-unit non-final part
/// or a total over the cap is refused, so the fetch loop always ends.
#[test]
fn a_part_that_cannot_finish_the_entry_is_refused() {
    // Bounded so the pre-fix code, which accepted every reply, fails here instead of hanging.
    const ROUNDS: usize = 10_000;
    let reply = |chunk: &str, end: i64, total: i64| {
        Json::object([
            ("part", Json::from(chunk)),
            ("part_end", Json::Int(end)),
            ("part_total", Json::Int(total)),
        ])
    };
    let cases: [(&str, &str, i64); 3] = [
        ("an empty part", "", i64::MAX),
        ("a one-unit part", "x", 1_000_000),
        ("a total over the cap", "x", MAX_PARTS_BYTES as i64 + 1),
    ];
    for (what, chunk, total) in cases {
        let mut parts = Parts::default();
        let refused_at = (0..ROUNDS).find(|_| {
            let end = parts.offset + 1;
            parts.add(&reply(chunk, end, total)).is_err()
        });
        assert!(refused_at.is_some(), "{what} was accepted {ROUNDS} times");
    }
}
