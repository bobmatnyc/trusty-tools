//! A Server-Sent Events reader for the turn stream (#12453 I6).
//!
//! Why: the turn stream arrives in network chunks that split records and
//! even UTF-8 characters anywhere; `ta tui` must read it as the page's
//! `EventSource` does.
//! What: [`SseParser::feed`] takes raw bytes and returns each complete
//! `(event, data)` record; a record ends at a blank line, `data:` lines join
//! with `\n`, and an incomplete tail is held for the next feed.
//! Test: `sse::tests::records_split_anywhere_arrive_whole`.

/// Bytes in, whole SSE records out.
#[derive(Debug, Default)]
pub struct SseParser {
    buf: Vec<u8>,
}

impl SseParser {
    /// Every record completed by `bytes`, in order.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<(String, String)> {
        self.buf.extend_from_slice(bytes);
        let mut out = Vec::new();
        while let Some(end) = find_blank_line(&self.buf) {
            let record: Vec<u8> = self.buf.drain(..end.1).collect();
            let text = String::from_utf8_lossy(&record[..end.0]);
            if let Some(r) = parse_record(&text) {
                out.push(r);
            }
        }
        out
    }
}

/// `(record end, end including the blank line)` of the first record in `buf`.
fn find_blank_line(buf: &[u8]) -> Option<(usize, usize)> {
    let lf = buf
        .windows(2)
        .position(|w| w == b"\n\n")
        .map(|i| (i, i + 2));
    let crlf = buf
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| (i, i + 4));
    match (lf, crlf) {
        (Some(a), Some(b)) => Some(if a.0 <= b.0 { a } else { b }),
        (a, b) => a.or(b),
    }
}

fn parse_record(text: &str) -> Option<(String, String)> {
    let mut event = String::from("message");
    let mut data: Vec<&str> = Vec::new();
    for line in text.lines() {
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => event = value.to_string(),
            "data" => data.push(value),
            _ => {}
        }
    }
    (!data.is_empty()).then(|| (event, data.join("\n")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_split_anywhere_arrive_whole() {
        let raw = "event: chunk\ndata: {\"text\": \"caf\u{e9}\"}\n\nevent: done\ndata: {}\n\n";
        for cut in 0..raw.len() {
            let mut p = SseParser::default();
            let mut got = p.feed(&raw.as_bytes()[..cut]);
            got.extend(p.feed(&raw.as_bytes()[cut..]));
            assert_eq!(
                got,
                vec![
                    ("chunk".to_string(), "{\"text\": \"caf\u{e9}\"}".to_string()),
                    ("done".to_string(), "{}".to_string()),
                ],
                "cut at {cut}"
            );
        }
    }

    #[test]
    fn a_comment_only_record_is_skipped() {
        let mut p = SseParser::default();
        assert!(p.feed(b": keepalive\n\n").is_empty());
        assert_eq!(
            p.feed(b"data: x\r\n\r\n"),
            vec![("message".into(), "x".into())]
        );
    }
}
