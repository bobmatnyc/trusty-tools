//! The text bodies of one sent mail. #14391
//!
//! Why: `bulk::message_bodies` skips a part it cannot decode without a word,
//! and reads into attached mails. An import would then keep "no own text" for
//! a mail that has one, or the text of others.
//! What: [`Bodies::of`] takes the first plain and the first HTML part of the
//! mail itself, decodes them by their charset, and says when a text was there
//! but could not be read.
//! Test: `bodies_are_decoded_by_their_charset_or_reported`,
//! `an_attached_mail_or_file_is_no_body`.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::Value;

/// The first plain and the first HTML text of a mail.
#[derive(Default)]
pub(super) struct Bodies {
    pub plain: Option<String>,
    pub html: Option<String>,
    /// Whether some text part could not be read.
    failed: bool,
}

impl Bodies {
    /// The bodies in the MIME payload `payload`.
    pub fn of(payload: &Value) -> Bodies {
        let mut out = Bodies::default();
        out.collect(payload);
        out
    }

    /// Whether a text could not be read and there is no other one.
    pub fn undecoded(&self) -> bool {
        let some = |t: &Option<String>| t.as_deref().is_some_and(|t| !t.trim().is_empty());
        self.failed && !some(&self.plain) && !some(&self.html)
    }

    /// Read `node` and its parts, depth first. A part with a file name and an
    /// attached mail are left out whole, also when they are the top part.
    fn collect(&mut self, node: &Value) {
        let mime = node["mimeType"].as_str().unwrap_or_default();
        let mime = mime.to_ascii_lowercase();
        let file = node["filename"].as_str().is_some_and(|f| !f.is_empty());
        if file || mime.starts_with("message/") {
            return;
        }
        let slot = match mime.as_str() {
            "text/plain" => Some(&mut self.plain),
            "text/html" => Some(&mut self.html),
            _ => None,
        };
        if let Some(slot) = slot.filter(|s| s.is_none()) {
            let body = &node["body"];
            let data = body["data"].as_str().unwrap_or_default();
            if data.is_empty() {
                // A body Google keeps apart has a size and no data.
                self.failed |= body["size"].as_u64().is_some_and(|size| size > 0);
            } else {
                match URL_SAFE_NO_PAD.decode(data.trim_end_matches('=')) {
                    Ok(bytes) => *slot = Some(decode(bytes, &charset(node))),
                    Err(_) => self.failed = true,
                }
            }
        }
        for part in node["parts"].as_array().into_iter().flatten() {
            self.collect(part);
        }
    }
}

/// The charset a part's `Content-Type` header names, in lower case, or "".
fn charset(node: &Value) -> String {
    let headers = node["headers"].as_array().into_iter().flatten();
    headers
        .filter(|h| {
            let name = h["name"].as_str().unwrap_or_default();
            name.eq_ignore_ascii_case("content-type")
        })
        .filter_map(|h| h["value"].as_str())
        .flat_map(|v| v.split(';'))
        .filter_map(|p| p.split_once('='))
        .find(|(key, _)| key.trim().eq_ignore_ascii_case("charset"))
        .map(|(_, v)| v.trim().trim_matches('"').to_ascii_lowercase())
        .unwrap_or_default()
}

/// `bytes` as text.
///
/// What: UTF-8 when they are that, whatever the header says: text of a
/// one-byte charset with a letter outside ASCII is almost never valid UTF-8.
/// Then the Western one-byte charsets. Any other one is read as UTF-8 with a
/// mark for each byte that is not.
fn decode(bytes: Vec<u8>, charset: &str) -> String {
    match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(e) => match charset {
            "iso-8859-1" | "latin1" | "latin-1" | "windows-1252" | "cp1252" | "us-ascii" => {
                e.as_bytes().iter().map(|b| western(*b)).collect()
            }
            _ => String::from_utf8_lossy(e.as_bytes()).into_owned(),
        },
    }
}

/// The character of the byte `b` in windows-1252, of which ISO 8859-1 is a
/// part. Source: <https://encoding.spec.whatwg.org/index-windows-1252.txt>.
fn western(b: u8) -> char {
    const HIGH: [u16; 32] = [
        0x20ac, 0x81, 0x201a, 0x192, 0x201e, 0x2026, 0x2020, 0x2021, 0x2c6, 0x2030, 0x160, 0x2039,
        0x152, 0x8d, 0x17d, 0x8f, 0x90, 0x2018, 0x2019, 0x201c, 0x201d, 0x2022, 0x2013, 0x2014,
        0x2dc, 0x2122, 0x161, 0x203a, 0x153, 0x9d, 0x17e, 0x178,
    ];
    match b {
        0x80..=0x9f => char::from_u32(u32::from(HIGH[usize::from(b - 0x80)])).unwrap_or('?'),
        _ => char::from(b),
    }
}
