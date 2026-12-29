//! Tests of the sent-mail reader against a loopback server. #14391

use std::time::{Duration, Instant};

use base64::Engine;
use chrono::{TimeZone, Utc};
use serde_json::json;
use wiremock::matchers::{method, path, query_param, query_param_is_missing};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::api::read_only::retry_after;

const PROFILE: &str = "/gmail.googleapis.com/gmail/v1/users/me/profile";
const MAILS: &str = "/gmail.googleapis.com/gmail/v1/users/me/messages";

fn reader(server: &MockServer, first_ms: u64, total_ms: u64) -> SentMailReader {
    let client = BaseClient::for_test_with_token("work")
        .with_loopback_root(&server.uri())
        .unwrap();
    SentMailReader::new(
        client,
        "work",
        Wait {
            first: Duration::from_millis(first_ms),
            total: Duration::from_millis(total_ms),
        },
    )
}

/// Answer the profile with `replies` once each, then with the address.
async fn profile_after(server: &MockServer, replies: Vec<ResponseTemplate>) {
    for reply in replies {
        Mock::given(path(PROFILE))
            .respond_with(reply)
            .up_to_n_times(1)
            .mount(server)
            .await;
    }
    Mock::given(path(PROFILE))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"emailAddress": "Ada@Example.com"})),
        )
        .mount(server)
        .await;
}

fn forbidden(reason: &str) -> ResponseTemplate {
    ResponseTemplate::new(403).set_body_json(json!({
        "error": {"code": 403, "message": "ada@example.com", "errors": [{"reason": reason}]}
    }))
}

#[tokio::test]
async fn rate_limits_are_waited_out() {
    let server = MockServer::start().await;
    profile_after(
        &server,
        vec![
            ResponseTemplate::new(429),
            forbidden("userRateLimitExceeded"),
            forbidden("rateLimitExceeded"),
            ResponseTemplate::new(503),
        ],
    )
    .await;
    let got = reader(&server, 1, 5_000).mailbox().await;
    assert_eq!(got.as_deref(), Ok("ada@example.com"));
    assert_eq!(server.received_requests().await.unwrap().len(), 5);
}

#[tokio::test]
async fn a_refusal_is_not_waited_for() {
    for (reply, want) in [
        (forbidden("insufficientPermissions"), ReadError::Refused),
        (ResponseTemplate::new(404), ReadError::Missing),
        (ResponseTemplate::new(400), ReadError::Status(400)),
        (
            ResponseTemplate::new(200).set_body_string("ada@example.com"),
            ReadError::BadReply,
        ),
    ] {
        let server = MockServer::start().await;
        profile_after(&server, vec![reply]).await;
        let got = reader(&server, 1, 5_000).mailbox().await;
        assert_eq!(got, Err(want));
        assert!(!want.to_string().contains('@'));
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }
    let server = MockServer::start().await;
    let mut other = reader(&server, 1, 5_000);
    other.reads.account = "nobody".into();
    assert_eq!(other.mailbox().await, Err(ReadError::SignIn));
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_wait_is_bounded_and_obeys_retry_after() {
    // Always limited: the read ends once the next pause passes the bound.
    let server = MockServer::start().await;
    Mock::given(path(PROFILE))
        .respond_with(ResponseTemplate::new(429))
        .mount(&server)
        .await;
    let got = reader(&server, 10, 100).mailbox().await;
    assert_eq!(got, Err(ReadError::Limited(429)));
    // Pauses 10, 20, 40; the next, 80, would pass 100.
    assert_eq!(server.received_requests().await.unwrap().len(), 4);

    // A longer pause that Google asks for is taken.
    let server = MockServer::start().await;
    profile_after(
        &server,
        vec![ResponseTemplate::new(429).insert_header("Retry-After", "1")],
    )
    .await;
    let start = Instant::now();
    assert!(reader(&server, 1, 5_000).mailbox().await.is_ok());
    assert!(start.elapsed() >= Duration::from_secs(1));

    // One that passes the bound ends the read at once.
    let server = MockServer::start().await;
    profile_after(
        &server,
        vec![ResponseTemplate::new(503).insert_header("Retry-After", "3600")],
    )
    .await;
    let got = reader(&server, 1, 5_000).mailbox().await;
    assert_eq!(got, Err(ReadError::Limited(503)));

    // The date form.
    let now = Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap();
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        "retry-after",
        "Fri, 02 Jan 2026 03:04:35 GMT".parse().unwrap(),
    );
    assert_eq!(retry_after(&headers, now), Some(Duration::from_secs(31)));
}

#[tokio::test]
async fn an_answer_that_is_no_page_is_refused() {
    for (reply, want) in [
        (json!({"resultSizeEstimate": 0}), Ok(0)),
        (json!({"messages": [], "resultSizeEstimate": 0}), Ok(0)),
        (json!({"messages": [{"id": "a1"}]}), Ok(1)),
        (json!({}), Err(ReadError::BadReply)),
        (json!([]), Err(ReadError::BadReply)),
        (json!({"resultSizeEstimate": "0"}), Err(ReadError::BadReply)),
        (json!({"resultSizeEstimate": 7}), Err(ReadError::BadReply)),
        (json!({"messages": []}), Err(ReadError::BadReply)),
        (
            json!({"messages": [], "resultSizeEstimate": 7}),
            Err(ReadError::BadReply),
        ),
        (
            json!({"resultSizeEstimate": 0, "nextPageToken": "p2"}),
            Err(ReadError::BadReply),
        ),
        (
            json!({"messages": {"id": "a1"}, "resultSizeEstimate": 1}),
            Err(ReadError::BadReply),
        ),
        (
            json!({"messages": [{"id": "a1"}, {"threadId": "t"}]}),
            Err(ReadError::BadReply),
        ),
        (
            json!({"messages": [{"id": "a1"}], "nextPageToken": 7}),
            Err(ReadError::BadReply),
        ),
    ] {
        let server = MockServer::start().await;
        Mock::given(path(MAILS))
            .respond_with(ResponseTemplate::new(200).set_body_json(&reply))
            .mount(&server)
            .await;
        let at = |s| Utc.timestamp_opt(s, 0).unwrap();
        let reader = reader(&server, 1, 100);
        let got = reader.list(at(1_000), at(2_000), None).await;
        assert_eq!(got.map(|p| p.messages.len()), want, "{reply}");
    }
}

#[tokio::test]
async fn an_empty_last_page_ends_a_listing() {
    let at = |s| Utc.timestamp_opt(s, 0).unwrap();
    for (last, want) in [
        (json!({"resultSizeEstimate": 1}), Ok(0)),
        (json!({"messages": [], "resultSizeEstimate": 1}), Ok(0)),
        (json!({}), Err(ReadError::BadReply)),
    ] {
        let server = MockServer::start().await;
        Mock::given(path(MAILS))
            .and(query_param("pageToken", "p2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(&last))
            .mount(&server)
            .await;
        Mock::given(path(MAILS))
            .and(query_param_is_missing("pageToken"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "messages": [{"id": "a1"}], "nextPageToken": "p2", "resultSizeEstimate": 1
            })))
            .mount(&server)
            .await;
        let reader = reader(&server, 1, 100);
        let full = reader.list(at(1_000), at(2_000), None).await.unwrap();
        assert_eq!((full.messages.len(), full.next.as_deref()), (1, Some("p2")));
        let got = reader
            .list(at(1_000), at(2_000), full.next.as_deref())
            .await;
        let got = got.map(|p| {
            assert_eq!(p.next, None);
            p.messages.len()
        });
        assert_eq!(got, want, "{last}");
    }
}

/// One MIME part with `bytes` as its body.
fn part(mime: &str, charset: &str, bytes: &[u8]) -> Value {
    let data = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
    json!({
        "mimeType": mime,
        "headers": [{"name": "content-type", "value": format!("{mime}; x=1; Charset=\"{charset}\"")}],
        "body": {"data": data, "size": bytes.len()}
    })
}

#[test]
fn bodies_are_decoded_by_their_charset_or_reported() {
    for (charset, bytes, want) in [
        ("utf-8", "caf\u{e9}".as_bytes(), "caf\u{e9}"),
        ("ISO-8859-1", b"caf\xe9".as_slice(), "caf\u{e9}"),
        (
            "windows-1252",
            b"\x93hi\x94 \x80".as_slice(),
            "\u{201c}hi\u{201d} \u{20ac}",
        ),
        // UTF-8 under another label, and bytes no charset here explains.
        ("iso-8859-1", "caf\u{e9}".as_bytes(), "caf\u{e9}"),
        ("utf-8", b"caf\xe9!".as_slice(), "caf\u{fffd}!"),
        ("x-unknown", b"\xff ok".as_slice(), "\u{fffd} ok"),
    ] {
        let got = Bodies::of(&part("Text/Plain", charset, bytes));
        assert_eq!(got.plain.as_deref(), Some(want), "{charset}");
        assert!(!got.undecoded());
    }
    let broken = json!({"mimeType": "text/plain", "body": {"data": "a*b", "size": 2}});
    let apart = json!({"mimeType": "text/plain", "body": {"attachmentId": "x", "size": 9}});
    let empty = json!({"mimeType": "text/plain", "body": {"size": 0}});
    assert!(Bodies::of(&broken).undecoded());
    assert!(Bodies::of(&apart).undecoded());
    assert!(!Bodies::of(&empty).undecoded());
    // Another text of the same mail will do.
    let html = part("text/html", "utf-8", b"<p>Hi</p>");
    let both = Bodies::of(&json!({"mimeType": "multipart/alternative", "parts": [broken, html]}));
    assert!(!both.undecoded());
    assert_eq!(both.html.as_deref(), Some("<p>Hi</p>"));
}

#[test]
fn an_attached_mail_or_file_is_no_body() {
    let own = part("text/html", "utf-8", b"<p>OWN</p>");
    let theirs = part("text/plain", "utf-8", b"BAD");
    let mut file = theirs.clone();
    file["filename"] = json!("a.txt");
    let attached = json!({"mimeType": "message/rfc822", "parts": [theirs]});
    let mail = json!({"mimeType": "multipart/mixed", "parts": [attached, file, own]});
    let got = Bodies::of(&mail);
    assert_eq!(got.plain, None);
    assert_eq!(got.html.as_deref(), Some("<p>OWN</p>"));
    // The same as the top part of the mail.
    for top in [attached, file] {
        let got = Bodies::of(&top);
        assert!(got.plain.is_none() && got.html.is_none() && !got.undecoded());
    }
}

#[tokio::test]
async fn the_reader_only_gets_and_lists_only_sent_mail() {
    let text = |t: &str| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(t);
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(MAILS))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "messages": [{"id": "a1", "threadId": "t1"}], "nextPageToken": "p 2"
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{MAILS}/a1")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "a1", "internalDate": "1767323045000", "labelIds": ["SENT"],
            "payload": {
                "mimeType": "multipart/mixed",
                "headers": [
                    {"name": "subject", "value": "Plan"},
                    {"name": "From", "value": "Ada <ada@example.com>"},
                    {"name": "Cc", "value": "cy@example.com"},
                    {"name": "To", "value": "Bo <bo@example.com>"}
                ],
                "parts": [
                    {"mimeType": "message/rfc822", "parts": [
                        {"mimeType": "text/plain", "body": {"data": text("of others")}}
                    ]},
                    {"mimeType": "text/plain", "body": {"data": text("mine")}}
                ]
            }
        })))
        .mount(&server)
        .await;
    Mock::given(path(format!("{MAILS}/b2")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"id": "zz", "internalDate": "1"})),
        )
        .mount(&server)
        .await;
    let reader = reader(&server, 1, 100);
    let after = Utc.timestamp_opt(1_000, 0).unwrap();
    let before = Utc.timestamp_opt(2_000, 0).unwrap();
    let page = reader.list(after, before, Some("p&1")).await.unwrap();
    assert_eq!(page.next.as_deref(), Some("p 2"));
    let mail = reader.message(&page.messages[0].0).await.unwrap();
    assert!(mail.sent);
    assert_eq!(mail.at_ms, 1_767_323_045_000);
    assert_eq!(mail.subject, "Plan");
    assert_eq!(mail.from, "Ada <ada@example.com>");
    assert_eq!(
        mail.recipients,
        vec!["Bo <bo@example.com>", "cy@example.com"]
    );
    assert_eq!(mail.plain.as_deref(), Some("mine"));
    assert_eq!(reader.message("b2").await, Err(ReadError::BadReply));
    assert_eq!(reader.message("a1/trash").await, Err(ReadError::BadReply));

    let seen = server.received_requests().await.unwrap();
    assert_eq!(seen.len(), 3);
    assert!(seen.iter().all(|r| r.method.as_str() == "GET"));
    let query: Vec<(String, String)> = seen[0].url.query_pairs().into_owned().collect();
    assert_eq!(
        query,
        vec![
            ("q".to_string(), "in:sent after:999 before:2000".to_string()),
            ("maxResults".to_string(), "500".to_string()),
            ("pageToken".to_string(), "p&1".to_string()),
        ]
    );
}
