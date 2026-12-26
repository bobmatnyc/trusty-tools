//! The `get_gmail_message_content` tool: one message as decoded text (#14446).
//!
//! Why: Gmail sends every body part base64-encoded. A model cannot read that,
//! and one long message filled a whole prompt.
//! What: [`read_message`] is the tool; [`readable`] turns Gmail's
//! `format=full` message into the answer. The library call
//! [`super::messages::get_gmail_message_content`] still returns Gmail's own
//! JSON, for the code that parses it.
//! Test: this file's `tests` module; no test reaches Google.

use anyhow::Result;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};

use super::messages::get_gmail_message_content;
use crate::api::client::BaseClient;

/// One message as [`readable`] shows it, or Gmail's own JSON on `raw: true`.
/// Test: `tests::the_tool_answers_decoded_text_and_raw_on_request`.
pub async fn read_message(client: &BaseClient, args: Value) -> Result<Value> {
    let raw = args.get("raw").and_then(Value::as_bool) == Some(true);
    let msg = get_gmail_message_content(client, args).await?;
    Ok(if raw { msg } else { readable(msg) })
}

/// What a walk over the parts of one message found.
#[derive(Default)]
struct Found {
    plain: Vec<String>,
    html: Vec<String>,
    attachments: Vec<Value>,
    notes: Vec<Value>,
}

/// `msg`, a Gmail `format=full` message, with its text decoded.
///
/// What: every top-level field but `payload` stays; `payload` keeps only its
/// `headers`. `unencoded_text` is the plain text, or the HTML when there is no
/// plain text, and `text_type` says which. `attachments` lists each file's
/// name, type, size and ID. `part_notes` names every part whose content is
/// missing, unreadable or left out. An answer with no `payload` (a Gmail
/// error) is returned unchanged.
///
/// `unencoded_text` sorts after every other field, so a cut answer loses text
/// and never an ID, a header or a note.
/// Test: `tests::plain_text_is_preferred_and_ids_headers_and_labels_stay`,
/// `tests::html_is_shown_only_without_plain_text`,
/// `tests::a_part_that_cannot_be_decoded_is_named`.
pub fn readable(mut msg: Value) -> Value {
    let Some(payload) = msg.get_mut("payload").map(Value::take) else {
        return msg;
    };
    let mut found = Found::default();
    walk(&payload, &mut found);
    let join = |parts: &[String]| parts.join("\n\n");
    let (plain, html) = (join(&found.plain), join(&found.html));
    let (kind, text) = if !plain.trim().is_empty() {
        if !html.trim().is_empty() {
            let note =
                json!({ "mimeType": "text/html", "note": "left out; the plain text is shown" });
            found.notes.push(note);
        }
        (json!("text/plain"), plain)
    } else if !html.trim().is_empty() {
        (json!("text/html"), html)
    } else {
        (Value::Null, String::new())
    };
    msg["payload"] = json!({ "headers": payload["headers"] });
    msg["attachments"] = Value::Array(found.attachments);
    msg["part_notes"] = Value::Array(found.notes);
    msg["text_type"] = kind;
    msg["unencoded_text"] = Value::String(text);
    msg
}

/// Sort `part` and the parts under it into `found`; nothing is skipped
/// without a note but a part Gmail says is empty.
/// Test: `tests::a_part_that_cannot_be_decoded_is_named`,
/// `tests::attachments_keep_name_size_and_id_and_no_content`.
fn walk(part: &Value, found: &mut Found) {
    let mime = part["mimeType"].as_str().unwrap_or("");
    let mime = mime.to_ascii_lowercase();
    let body = &part["body"];
    let named = part["filename"].as_str().is_some_and(|f| !f.is_empty());
    let mut note = |text: &str| {
        let row = json!({ "mimeType": mime, "size": body["size"], "note": text });
        found.notes.push(row);
    };
    let children = part["parts"].as_array().filter(|p| !p.is_empty());
    if named || body["attachmentId"].is_string() {
        if children.is_some() {
            note("an attached message; its own text and files are not shown");
        } else if !named && mime.starts_with("text/") {
            note("text sent apart from the message; only its attachment ID is given");
        }
        found.attachments.push(json!({
            "filename": part["filename"],
            "mimeType": part["mimeType"],
            "size": body["size"],
            "attachmentId": body["attachmentId"],
        }));
        return;
    }
    if let Some(children) = children {
        children.iter().for_each(|child| walk(child, found));
        return;
    }
    let Some(data) = body["data"].as_str() else {
        if body["size"].as_u64() != Some(0) {
            note("came without its content");
        }
        return;
    };
    if mime != "text/plain" && mime != "text/html" {
        note("neither plain text nor HTML; its content is not shown");
        return;
    }
    let Ok(bytes) = URL_SAFE_NO_PAD.decode(data.trim_end_matches('=')) else {
        note("could not be decoded; its content is not shown");
        return;
    };
    let text = String::from_utf8(bytes).unwrap_or_else(|e| {
        note("holds bytes that are not UTF-8; each is shown as U+FFFD");
        String::from_utf8_lossy(e.as_bytes()).into_owned()
    });
    if mime == "text/html" {
        found.html.push(text);
    } else {
        found.plain.push(text);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use wiremock::matchers::any;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::server::{AppState, handle_tool_call};

    fn part(mime: &str, content: &[u8]) -> Value {
        json!({ "mimeType": mime, "filename": "", "body": {
            "size": content.len(), "data": URL_SAFE_NO_PAD.encode(content) } })
    }

    fn file(name: &str) -> Value {
        json!({ "mimeType": "application/pdf", "filename": name,
                "body": { "size": 1234, "attachmentId": "att-1" } })
    }

    fn message(parts: Vec<Value>) -> Value {
        json!({
            "id": "m-1", "threadId": "t-1", "labelIds": ["INBOX"], "snippet": "Hello",
            "payload": {
                "mimeType": "multipart/mixed", "filename": "", "body": { "size": 0 },
                "headers": [{ "name": "Subject", "value": "Plan" }],
                "parts": parts,
            }
        })
    }

    /// Whether some note of `out` holds `text`.
    fn noted(out: &Value, text: &str) -> bool {
        out["part_notes"].to_string().contains(text)
    }

    /// Plain text wins, the left-out HTML is said, and every field a caller
    /// uses stays; the text is the last field, so a cut loses nothing else.
    #[test]
    fn plain_text_is_preferred_and_ids_headers_and_labels_stay() {
        let alternative = json!({ "mimeType": "multipart/alternative", "parts": [
            part("text/plain", "Café at 3.".as_bytes()),
            part("text/html", b"<p>rich</p>"),
        ] });
        let raw = message(vec![alternative]);
        let out = readable(raw.clone());
        assert_eq!(out["unencoded_text"], "Café at 3.");
        assert_eq!(out["text_type"], "text/plain");
        for field in ["id", "threadId", "labelIds", "snippet"] {
            assert_eq!(out[field], raw[field], "{field}");
        }
        assert_eq!(out["payload"]["headers"], raw["payload"]["headers"]);
        assert!(noted(&out, "the plain text is shown"), "{out}");
        assert!(!out.to_string().contains("rich"), "{out}");
        assert!(
            out.to_string()
                .ends_with(r#""unencoded_text":"Café at 3."}"#)
        );
    }

    /// HTML is the text when no part has plain text, or only blank plain text.
    #[test]
    fn html_is_shown_only_without_plain_text() {
        for parts in [
            vec![part("text/html", b"<p>rich</p>")],
            vec![
                part("text/plain", b" \n"),
                part("text/html", b"<p>rich</p>"),
            ],
        ] {
            let out = readable(message(parts));
            assert_eq!(out["unencoded_text"], "<p>rich</p>");
            assert_eq!(out["text_type"], "text/html");
        }
    }

    /// A file is a name, a type, a size and an ID; its content never shows,
    /// and an attached message is said to be left out.
    #[test]
    fn attachments_keep_name_size_and_id_and_no_content() {
        let mut inline = part("text/plain", b"file content");
        inline["filename"] = json!("notes.txt");
        let mut forwarded = file("forwarded.eml");
        forwarded["parts"] = json!([part("text/plain", b"inner text")]);
        let out = readable(message(vec![
            part("text/plain", b"See the files."),
            file("plan.pdf"),
            inline,
            forwarded,
        ]));
        assert_eq!(out["unencoded_text"], "See the files.");
        let files = out["attachments"].as_array().expect("attachments");
        assert_eq!(files.len(), 3, "{out}");
        assert_eq!(
            files[0],
            json!({ "filename": "plan.pdf", "mimeType": "application/pdf",
                    "size": 1234, "attachmentId": "att-1" })
        );
        assert_eq!(files[1]["filename"], "notes.txt");
        assert!(noted(&out, "an attached message"), "{out}");
    }

    /// Fail-Open Check: a part that is broken, absent, detached or of another
    /// type is named in `part_notes`; the readable parts still show.
    #[test]
    fn a_part_that_cannot_be_decoded_is_named() {
        let mut broken = part("text/plain", b"");
        broken["body"] = json!({ "size": 9, "data": "!!not base64!!" });
        let mut absent = part("text/plain", b"");
        absent["body"] = json!({ "size": 9 });
        let mut detached = part("text/html", b"");
        detached["body"] = json!({ "size": 9, "attachmentId": "att-2" });
        for (bad, why) in [
            (broken, "could not be decoded"),
            (absent, "came without its content"),
            (detached, "sent apart from the message"),
            (
                part("text/calendar", b"BEGIN"),
                "neither plain text nor HTML",
            ),
        ] {
            let out = readable(message(vec![bad, part("text/plain", b"The rest.")]));
            assert!(noted(&out, why), "{why}: {out}");
            assert_eq!(out["unencoded_text"], "The rest.", "{why}");
        }
        let out = readable(message(vec![part("text/plain", b"Caf\xe9")]));
        assert_eq!(out["unencoded_text"], "Caf\u{fffd}");
        assert!(noted(&out, "not UTF-8"), "{out}");
    }

    /// The tool itself, over a stand-in for Google: decoded by default,
    /// Gmail's own JSON on `raw: true`, and an error answer unchanged.
    #[tokio::test]
    async fn the_tool_answers_decoded_text_and_raw_on_request() {
        let gmail = message(vec![part("text/plain", b"Hello there.")]);
        let refused = json!({ "error": { "code": 404, "message": "Not Found" } });
        for (served, raw, want) in [
            (&gmail, false, readable(gmail.clone())),
            (&gmail, true, gmail.clone()),
            (&refused, false, refused.clone()),
        ] {
            let server = MockServer::start().await;
            Mock::given(any())
                .respond_with(ResponseTemplate::new(200).set_body_json(served))
                .mount(&server)
                .await;
            let client = BaseClient::for_test_with_token("reader")
                .with_loopback_root(&server.uri())
                .expect("loopback");
            let state = AppState {
                client: Arc::new(client),
            };
            let args = json!({ "message_id": "m-1", "raw": raw });
            let out = handle_tool_call(&state, "get_gmail_message_content", args).await;
            assert_eq!(out, want, "raw={raw}");
        }
    }
}
