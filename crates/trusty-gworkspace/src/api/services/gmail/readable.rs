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

/// What a walk over the parts of one message found beside its text.
#[derive(Default)]
struct Found {
    attachments: Vec<Value>,
    notes: Vec<Value>,
}

/// The decoded text of one part, never blank.
struct Text {
    html: bool,
    text: String,
}

/// `msg`, a Gmail `format=full` message, with its text decoded.
///
/// What: every top-level field but `payload` stays; `payload` keeps only its
/// `headers`. `unencoded_text` is the text of every part [`walk`] keeps, in
/// the mail's order, and `text_type` names its type or types. `attachments`
/// lists each file's name, type, size and ID. `part_notes` names every part
/// whose content is missing, unreadable or left out. An answer with no
/// `payload` (a Gmail error) is returned unchanged.
///
/// `unencoded_text` sorts after every other field, so a cut answer loses text
/// and never an ID, a header or a note.
/// Test: `tests::plain_text_is_preferred_and_ids_headers_and_labels_stay`,
/// `tests::plain_is_chosen_inside_each_alternative_only`,
/// `tests::a_part_that_cannot_be_decoded_is_named`.
pub fn readable(mut msg: Value) -> Value {
    let Some(payload) = msg.get_mut("payload").map(Value::take) else {
        return msg;
    };
    let mut found = Found::default();
    let texts = walk(&payload, &mut found);
    let html = texts.iter().any(|t| t.html);
    let plain = texts.iter().any(|t| !t.html);
    let kind = match (plain, html) {
        (true, true) => json!("text/plain and text/html"),
        (true, false) => json!("text/plain"),
        (false, true) => json!("text/html"),
        (false, false) => Value::Null,
    };
    let texts: Vec<String> = texts.into_iter().map(|t| t.text).collect();
    msg["payload"] = json!({ "headers": payload["headers"] });
    msg["attachments"] = Value::Array(found.attachments);
    msg["part_notes"] = Value::Array(found.notes);
    msg["text_type"] = kind;
    msg["unencoded_text"] = Value::String(texts.join("\n\n"));
    msg
}

/// The text of `part` and the parts under it, in order; files and notes go to
/// `found`. Nothing is skipped without a note but a part Gmail says is empty
/// and a blank text.
/// Test: `tests::a_part_that_cannot_be_decoded_is_named`,
/// `tests::a_part_with_content_in_an_unusual_place_is_named`,
/// `tests::attachments_keep_name_size_and_id_and_no_content`.
fn walk(part: &Value, found: &mut Found) -> Vec<Text> {
    let mime = part["mimeType"].as_str().unwrap_or("");
    let mime = mime.to_ascii_lowercase();
    let body = &part["body"];
    let named = part["filename"].as_str().is_some_and(|f| !f.is_empty());
    let stored = body["attachmentId"].is_string();
    let mut note = |text: &str| {
        let row = json!({ "mimeType": mime, "size": body["size"], "note": text });
        found.notes.push(row);
    };
    let children = part["parts"].as_array().filter(|p| !p.is_empty());
    if named || stored {
        if children.is_some() {
            note("an attached message; its own text and files are not shown");
        } else if !stored {
            note("a file with no attachment ID; its content is not shown");
        } else if !named && mime.starts_with("text/") {
            note("text sent apart from the message; only its attachment ID is given");
        }
        found.attachments.push(json!({
            "filename": part["filename"],
            "mimeType": part["mimeType"],
            "size": body["size"],
            "attachmentId": body["attachmentId"],
        }));
        return Vec::new();
    }
    let data = body["data"].as_str().filter(|d| !d.is_empty());
    let size = body["size"].as_u64();
    if let Some(children) = children {
        if data.is_some() || size.is_some_and(|s| s > 0) {
            note("has content of its own beside its parts; that content is not shown");
        }
        let texts: Vec<Vec<Text>> = children.iter().map(|child| walk(child, found)).collect();
        return if mime == "multipart/alternative" {
            choose(texts, found)
        } else {
            texts.into_iter().flatten().collect()
        };
    }
    let Some(data) = data else {
        if size != Some(0) {
            note("came without its content");
        }
        return Vec::new();
    };
    if mime != "text/plain" && mime != "text/html" {
        note("neither plain text nor HTML; its content is not shown");
        return Vec::new();
    }
    let Ok(bytes) = URL_SAFE_NO_PAD.decode(data.trim_end_matches('=')) else {
        note("could not be decoded; its content is not shown");
        return Vec::new();
    };
    // Gmail sends UTF-8 whatever charset the part's header names, so the bytes
    // decide. ESC `$` opens an ISO-2022 text, which is valid UTF-8 too.
    let shifted = bytes.windows(2).any(|w| w == b"\x1b$");
    match String::from_utf8(bytes) {
        Ok(text) if !shifted => {
            let html = mime == "text/html";
            let kept = (!text.trim().is_empty()).then_some(Text { html, text });
            kept.into_iter().collect()
        }
        _ => {
            note("is not in UTF-8; its content is not shown");
            Vec::new()
        }
    }
}

/// The one version to show of `versions`, the children of one
/// `multipart/alternative`: the first that is plain text only, else the first
/// with text. Every other version with text gets a note.
///
/// Why: only here do two parts hold the same text. An HTML mail with the
/// plain footer of a mailing list is two texts, and both must show.
/// Test: `tests::plain_is_chosen_inside_each_alternative_only`.
fn choose(mut versions: Vec<Vec<Text>>, found: &mut Found) -> Vec<Text> {
    versions.retain(|texts| !texts.is_empty());
    if versions.is_empty() {
        return Vec::new();
    }
    let plain = |texts: &Vec<Text>| texts.iter().all(|t| !t.html);
    let shown = versions.remove(versions.iter().position(plain).unwrap_or(0));
    for texts in &versions {
        let html = texts.iter().any(|t| t.html);
        let mime = if html { "text/html" } else { "text/plain" };
        found.notes.push(json!({
            "mimeType": mime,
            "note": "another version of a text that is shown; left out",
        }));
    }
    shown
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
        let raw = message(vec![alternative(vec![
            part("text/plain", "Café at 3.".as_bytes()),
            part("text/html", b"<p>rich</p>"),
        ])]);
        let out = readable(raw.clone());
        assert_eq!(out["unencoded_text"], "Café at 3.");
        assert_eq!(out["text_type"], "text/plain");
        for field in ["id", "threadId", "labelIds", "snippet"] {
            assert_eq!(out[field], raw[field], "{field}");
        }
        assert_eq!(out["payload"]["headers"], raw["payload"]["headers"]);
        assert!(
            noted(&out, "another version of a text that is shown"),
            "{out}"
        );
        assert!(!out.to_string().contains("rich"), "{out}");
        assert!(
            out.to_string()
                .ends_with(r#""unencoded_text":"Café at 3."}"#)
        );
    }

    fn alternative(parts: Vec<Value>) -> Value {
        json!({ "mimeType": "multipart/alternative", "parts": parts })
    }

    /// Plain wins only over its own alternative; every other text shows, in
    /// the mail's order. `left_out` counts the versions a note names.
    #[test]
    fn plain_is_chosen_inside_each_alternative_only() {
        let html = || part("text/html", b"<p>rich</p>");
        let plain = || part("text/plain", b"body");
        let footer = || part("text/plain", b"list footer");
        let blank = part("text/plain", b" \n");
        let mut broken = plain();
        broken["body"]["data"] = json!("!!not base64!!");
        let nested = json!({ "mimeType": "multipart/mixed", "parts": [html(), footer()] });
        let both = "text/plain and text/html";
        for (parts, text, kind, left_out) in [
            // An HTML mail with the plain footer of a mailing list.
            (
                vec![html(), footer()],
                "<p>rich</p>\n\nlist footer",
                both,
                0,
            ),
            (
                vec![alternative(vec![plain(), html()]), footer()],
                "body\n\nlist footer",
                "text/plain",
                1,
            ),
            (
                vec![alternative(vec![html(), plain()])],
                "body",
                "text/plain",
                1,
            ),
            // Each alternative chooses for itself.
            (
                vec![
                    alternative(vec![plain(), html()]),
                    alternative(vec![html()]),
                ],
                "body\n\n<p>rich</p>",
                both,
                1,
            ),
            // A version with HTML in it is not a plain version.
            (
                vec![alternative(vec![nested, plain()])],
                "body",
                "text/plain",
                1,
            ),
            // No usable plain version: the HTML shows.
            (vec![html()], "<p>rich</p>", "text/html", 0),
            (
                vec![alternative(vec![blank, html()])],
                "<p>rich</p>",
                "text/html",
                0,
            ),
            (
                vec![alternative(vec![broken, html()])],
                "<p>rich</p>",
                "text/html",
                0,
            ),
        ] {
            let out = readable(message(parts));
            assert_eq!(out["unencoded_text"], text, "{out}");
            assert_eq!(out["text_type"], kind, "{out}");
            let notes = out["part_notes"].to_string();
            assert_eq!(notes.matches("left out").count(), left_out, "{out}");
        }
    }

    /// A named text with no attachment ID, and content a part holds beside its
    /// children, are named in `part_notes`; the children still show.
    #[test]
    fn a_part_with_content_in_an_unusual_place_is_named() {
        let mut inline = part("text/plain", b"file content");
        inline["filename"] = json!("notes.txt");
        let mut parent = part("multipart/mixed", b"own content");
        parent["parts"] = json!([part("text/plain", b"The rest.")]);
        let out = readable(message(vec![inline, parent]));
        assert!(noted(&out, "a file with no attachment ID"), "{out}");
        assert!(noted(&out, "content of its own beside its parts"), "{out}");
        assert_eq!(out["unencoded_text"], "The rest.");

        // A stored file and a plain container need no note.
        let out = readable(message(vec![file("plan.pdf")]));
        assert_eq!(out["part_notes"], json!([]), "{out}");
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
            // Latin-1, and ISO-2022-JP, whose bytes are all ASCII.
            (part("text/plain", b"Caf\xe9"), "not in UTF-8"),
            (part("text/plain", b"\x1b$B$3$s\x1b(B"), "not in UTF-8"),
        ] {
            let out = readable(message(vec![bad, part("text/plain", b"The rest.")]));
            assert!(noted(&out, why), "{why}: {out}");
            assert_eq!(out["unencoded_text"], "The rest.", "{why}");
        }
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
