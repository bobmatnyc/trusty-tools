//! A Server-Sent Events reader for the turn stream (#12453 I6).
//!
//! Why: the turn stream arrives in network chunks that split records and
//! even UTF-8 characters anywhere; `ta tui` must read it as the page's
//! `EventSource` does, without letting one endless record grow memory.
//! What: [`SseParser::feed`] takes raw bytes and returns each complete
//! `(event, data)` record; a record ends at a blank line, `data:` lines join
//! with `\n`, and an incomplete tail is held for the next feed. A record, or
//! a held tail, longer than the parser's cap is an [`SseError::TooLarge`].
//! Test: `sse::tests::records_split_anywhere_arrive_whole`,
//! `sse::tests::a_record_over_the_cap_is_refused_not_buffered`.

/// The largest SSE record `ta tui` holds: one whole reply rides in a single
/// `chunk` record, so this leaves room for a long document (#12453).
pub const MAX_SSE_RECORD_BYTES: usize = 4 * 1024 * 1024;

/// A turn stream `ta tui` stops reading.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SseError {
    /// A record, or the unfinished tail of one, passed the cap.
    #[error("an event passed {cap} bytes without ending")]
    TooLarge { cap: usize },
}

/// Bytes in, whole SSE records out.
#[derive(Debug)]
pub struct SseParser {
    buf: Vec<u8>,
    /// Bytes of `buf` already searched for a blank line.
    scanned: usize,
    cap: usize,
}

impl Default for SseParser {
    fn default() -> Self {
        Self::with_cap(MAX_SSE_RECORD_BYTES)
    }
}

impl SseParser {
    /// A parser that refuses a record longer than `cap` bytes.
    pub fn with_cap(cap: usize) -> Self {
        Self {
            buf: Vec::new(),
            scanned: 0,
            cap,
        }
    }

    /// Every record completed by `bytes`, in order.
    ///
    /// Why: an unbounded buffer let a server that never ends a record grow
    /// `ta tui` without limit (#12453).
    /// What: appends `bytes`, drains each record that ends at a blank line,
    /// and fails once a record or the held tail passes the cap. The buffer
    /// then holds at most the cap plus one feed.
    /// Test: `sse::tests::a_record_over_the_cap_is_refused_not_buffered`.
    pub fn feed(&mut self, bytes: &[u8]) -> Result<Vec<(String, String)>, SseError> {
        self.buf.extend_from_slice(bytes);
        let mut out = Vec::new();
        // a blank line can straddle the previous feed by up to three bytes
        while let Some(end) = find_blank_line(&self.buf, self.scanned.saturating_sub(3)) {
            if end.0 > self.cap {
                return Err(SseError::TooLarge { cap: self.cap }); // See #12453
            }
            let record: Vec<u8> = self.buf.drain(..end.1).collect();
            self.scanned = 0;
            let text = String::from_utf8_lossy(&record[..end.0]);
            if let Some(r) = parse_record(&text) {
                out.push(r);
            }
        }
        self.scanned = self.buf.len();
        if self.buf.len() > self.cap {
            return Err(SseError::TooLarge { cap: self.cap }); // See #12453
        }
        Ok(out)
    }
}

/// `(record end, end including the blank line)` of the first record in
/// `buf`, searching from `from` (no blank line ends before it).
fn find_blank_line(buf: &[u8], from: usize) -> Option<(usize, usize)> {
    let tail = buf.get(from..)?;
    let lf = tail
        .windows(2)
        .position(|w| w == b"\n\n")
        .map(|i| (i, i + 2));
    let crlf = tail
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| (i, i + 4));
    let first = match (lf, crlf) {
        (Some(a), Some(b)) => Some(if a.0 <= b.0 { a } else { b }),
        (a, b) => a.or(b),
    };
    first.map(|(end, past)| (from + end, from + past))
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
            let mut got = p.feed(&raw.as_bytes()[..cut]).expect("under cap");
            got.extend(p.feed(&raw.as_bytes()[cut..]).expect("under cap"));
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
        assert!(p.feed(b": keepalive\n\n").expect("small").is_empty());
        assert_eq!(
            p.feed(b"data: x\r\n\r\n").expect("small"),
            vec![("message".into(), "x".into())]
        );
    }

    // See #12453: a record that never ends must not grow the buffer forever.
    #[test]
    fn a_record_over_the_cap_is_refused_not_buffered() {
        let mut p = SseParser::with_cap(64);
        assert_eq!(
            p.feed(b"data: ok\n\n").expect("small"),
            vec![("message".into(), "ok".into())]
        );
        // an unfinished record fed in small pieces past the cap
        let mut refused = None;
        for i in 0..100 {
            match p.feed(b"data: xxxxxxxx") {
                Ok(got) => assert!(got.is_empty(), "feed {i}"),
                Err(e) => {
                    refused = Some(e);
                    break;
                }
            }
        }
        assert_eq!(refused, Some(SseError::TooLarge { cap: 64 }));
        // a whole oversized record in one feed is refused too
        let mut p = SseParser::with_cap(64);
        let big = format!("data: {}\n\n", "y".repeat(100));
        assert_eq!(p.feed(big.as_bytes()), Err(SseError::TooLarge { cap: 64 }));
    }
}
