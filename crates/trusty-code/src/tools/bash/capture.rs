//! Output capture and result rendering for the `bash` tool.
//!
//! Why: #13820: the old reader kept only the first bytes of a stream and then
//! stopped reading, so the tail was lost and a writer of more than the pipe
//! buffer blocked until the timeout. A signal was reported as exit code -1.
//! What: [`Capture`] keeps a bounded head and tail of one stream; [`drain`]
//! reads a stream to EOF into one; [`render`] formats both streams and a
//! status trailer of one line per fact.
//! Test: `bash::tests::output_over_the_cap_keeps_head_and_tail_with_a_marker`,
//! `a_signal_is_not_reported_as_exit_minus_one`,
//! `a_timeout_returns_the_output_captured_so_far`,
//! `a_command_writing_over_1_mib_finishes_without_blocking`.

use std::collections::VecDeque;
use std::process::ExitStatus;

use tokio::io::{AsyncRead, AsyncReadExt};

/// The bounded head and tail of one output stream.
///
/// Why: #13820: the end of a build or test log carries the verdict, so a cap
/// must keep the tail as well as the head.
/// What: the first `cap / 2` bytes go to `head`, the last `cap - cap / 2`
/// bytes stay in `tail`; `total` counts every byte seen. Memory stays within
/// `cap` however much the stream writes.
/// Test: `bash::tests::output_over_the_cap_keeps_head_and_tail_with_a_marker`.
pub(crate) struct Capture {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    head_cap: usize,
    tail_cap: usize,
    total: u64,
}

impl Capture {
    /// An empty capture that keeps at most `cap` bytes.
    pub(crate) fn new(cap: usize) -> Self {
        let head_cap = cap / 2;
        Self {
            head: Vec::new(),
            tail: VecDeque::new(),
            head_cap,
            tail_cap: cap - head_cap,
            total: 0,
        }
    }

    /// Appends `chunk`; bytes between the head and the tail are dropped.
    pub(crate) fn push(&mut self, chunk: &[u8]) {
        self.total = self.total.saturating_add(chunk.len() as u64);
        let take = self
            .head_cap
            .saturating_sub(self.head.len())
            .min(chunk.len());
        self.head.extend_from_slice(&chunk[..take]);
        let rest = &chunk[take..];
        let keep = rest.len().min(self.tail_cap);
        let overflow = (self.tail.len() + keep).saturating_sub(self.tail_cap);
        self.tail.drain(..overflow);
        self.tail.extend(&rest[rest.len() - keep..]);
    }

    fn kept(&self) -> u64 {
        (self.head.len() + self.tail.len()) as u64
    }

    /// Whether any byte of the stream was dropped.
    pub(crate) fn truncated(&self) -> bool {
        self.total > self.kept()
    }

    /// The kept bytes as lossy UTF-8, with a marker where bytes were dropped.
    fn text(&self) -> String {
        let (tail_a, tail_b) = self.tail.as_slices();
        if !self.truncated() {
            // Head and tail are contiguous: join them before decoding so a
            // character split across the two is not replaced.
            let mut all = self.head.clone();
            all.extend_from_slice(tail_a);
            all.extend_from_slice(tail_b);
            return String::from_utf8_lossy(&all).into_owned();
        }
        let mut tail = Vec::with_capacity(self.tail.len());
        tail.extend_from_slice(tail_a);
        tail.extend_from_slice(tail_b);
        format!(
            "{}\n[... {} bytes omitted: output truncated, kept the first {} and the last {} of {} bytes ...]\n{}",
            String::from_utf8_lossy(&self.head),
            self.total - self.kept(),
            self.head.len(),
            self.tail.len(),
            self.total,
            String::from_utf8_lossy(&tail),
        )
    }
}

/// Reads `reader` to EOF into `capture`.
///
/// Why: #13820: a reader that stops at the cap leaves the pipe full, and the
/// child then blocks on its next write.
/// What: reads until EOF or a read error and pushes every chunk. Cancel-safe:
/// a chunk is pushed in the same poll that read it, so dropping the future
/// loses no byte already read.
/// Test: `bash::tests::a_command_writing_over_1_mib_finishes_without_blocking`.
pub(crate) async fn drain<R: AsyncRead + Unpin>(reader: &mut R, capture: &mut Capture) {
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => capture.push(&buf[..n]),
        }
    }
}

/// The signal that ended the process, if one did.
fn signal_of(status: &ExitStatus) -> Option<i32> {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        status.signal()
    }
    #[cfg(not(unix))]
    {
        let _ = status;
        None
    }
}

/// Formats the captured streams and a status trailer.
///
/// Why: #13820: exit code, signal, timeout and truncation are separate facts;
/// folding them into one number invented a status (-1 for a signal).
/// What: `stdout:` and `stderr:` sections for the non-empty streams, then
/// `truncated: <streams>` and `signal: <N>` lines when they apply, then
/// `exit_code: <N>`, or `exit_code: none` when the process had no exit code
/// (a signal, or a status that could not be read). `redundant_run` reads a
/// pass from a last line of `exit_code: 0`, so a timeout appends
/// `timed_out: true` after it and never reads as a pass.
/// Test: `bash::tests::a_signal_is_not_reported_as_exit_minus_one`,
/// `a_timeout_returns_the_output_captured_so_far`, `stdout_truncation`.
pub(crate) fn render(
    stdout: &Capture,
    stderr: &Capture,
    status: Option<ExitStatus>,
    timed_out: bool,
) -> String {
    let mut out = String::new();
    for (label, capture) in [("stdout", stdout), ("stderr", stderr)] {
        if capture.total == 0 {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        let text = capture.text();
        out.push_str(label);
        out.push_str(":\n");
        out.push_str(&text);
        if !text.ends_with('\n') {
            out.push('\n');
        }
    }
    let truncated: Vec<&str> = [("stdout", stdout), ("stderr", stderr)]
        .into_iter()
        .filter(|(_, c)| c.truncated())
        .map(|(label, _)| label)
        .collect();
    if !truncated.is_empty() {
        out.push_str(&format!("truncated: {}\n", truncated.join(", ")));
    }
    if let Some(signal) = status.as_ref().and_then(signal_of) {
        out.push_str(&format!("signal: {signal}\n"));
    }
    match status.and_then(|s| s.code()) {
        Some(code) => out.push_str(&format!("exit_code: {code}")),
        None => out.push_str("exit_code: none"),
    }
    if timed_out {
        out.push_str("\ntimed_out: true");
    }
    out
}
