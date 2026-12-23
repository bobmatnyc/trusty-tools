//! Where the Runner's lines go: each instance's existing log (#12951).
//!
//! Why: P3 adds no log file. A per-instance ask daemon wrote to
//! `<data dir>/trusty-agents-<id>.log`; in one process every instance shares
//! stderr, so its lines would mix. Each instance's lines therefore go to its
//! own existing log, and only process-wide lines stay on stderr.
//! What: [`InstanceLog`] appends one line per write. [`RoutedWriter`] is the
//! tracing writer: an event emitted inside an instance's task (the
//! [`scope`]d supervisor and, through [`inherit`], each connection handler)
//! goes to that instance's log; any other event goes to stderr.
//! Test: `super::tests::each_instance_logs_to_its_own_file`.

use std::future::Future;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

tokio::task_local! {
    static INSTANCE_LOG: Arc<InstanceLog>;
}

/// One instance's log: a file path, or stderr when it has none (tests).
#[derive(Debug, Clone)]
pub struct InstanceLog {
    path: Option<PathBuf>,
}

impl InstanceLog {
    /// The log at `path`, created on the first write.
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self {
            path: Some(path.into()),
        }
    }

    /// A log that writes to stderr.
    pub fn stderr() -> Self {
        Self { path: None }
    }

    /// The file, if this log has one.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Append `line` and a newline in one write; where it went.
    ///
    /// What: a file that cannot be opened or written falls back to stderr,
    /// so the line is never lost silently; the failure is named there.
    /// Test: `super::tests::an_unwritable_log_falls_back_without_panicking`,
    /// `an_unwritable_instance_log_falls_back_to_stderr` (`tests/runner.rs`).
    pub fn line(&self, line: &str) -> Sink {
        let text = format!("{line}\n");
        self.write_all(text.as_bytes())
    }

    /// [`Self::line`], unless `line` is one of the log's last two lines.
    ///
    /// Why: #12951 fix round — under KeepAlive a Runner that cannot host
    /// restarts about every 10 s; each start would add the same lines to an
    /// unrotated log. Two lines, because such a start writes two (`not
    /// hosted`, then `not started`). A state change writes a new line.
    /// What: `None` when skipped. A log that cannot be read is written.
    /// Test: `super::tests::a_repeated_line_is_written_once_per_state_change`.
    pub fn line_once(&self, line: &str) -> Option<Sink> {
        let seen = self
            .path
            .as_deref()
            .and_then(|p| last_lines(p, 2).ok())
            .unwrap_or_default();
        if seen.iter().any(|l| l == line) {
            return None;
        }
        Some(self.line(line))
    }

    fn write_all(&self, bytes: &[u8]) -> Sink {
        if let Some(path) = &self.path {
            let written = open_append(path).and_then(|mut f| f.write_all(bytes));
            match written {
                Ok(()) => return Sink::File,
                // #12951 Fail-Open Check: the line still reaches stderr, with why.
                Err(e) => {
                    let _ = writeln!(std::io::stderr(), "log {} unwritable: {e}", path.display());
                }
            }
        }
        let _ = std::io::stderr().write_all(bytes);
        Sink::Stderr
    }
}

/// Where a log line went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sink {
    /// The instance's log file.
    File,
    /// stderr: the log has no file, or the file could not be written.
    Stderr,
}

/// The last `n` non-empty lines of `path`, read from its last 8 KiB.
fn last_lines(path: &Path, n: usize) -> std::io::Result<Vec<String>> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    const TAIL: u64 = 8 * 1024;
    let mut file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(TAIL)))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let mut lines: Vec<String> = text
        .lines()
        .rev()
        .filter(|l| !l.is_empty())
        .take(n)
        .map(str::to_string)
        .collect();
    lines.reverse();
    Ok(lines)
}

fn open_append(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
}

/// Run `work` with `log` as the current instance's log.
pub fn scope<F: Future>(log: Arc<InstanceLog>, work: F) -> impl Future<Output = F::Output> {
    INSTANCE_LOG.scope(log, work)
}

/// `work`, carrying the current instance's log into a spawned task.
///
/// Why: a task-local does not cross `tokio::spawn`; the ask daemon's
/// connection handlers are spawned, and their tracing must reach the same
/// instance log. Outside a Runner instance this returns `work` unchanged.
pub(crate) fn inherit<F>(work: F) -> Pin<Box<dyn Future<Output = F::Output> + Send>>
where
    F: Future + Send + 'static,
{
    match INSTANCE_LOG.try_with(Arc::clone) {
        Ok(log) => Box::pin(INSTANCE_LOG.scope(log, work)),
        Err(_) => Box::pin(work),
    }
}

/// The tracing writer that routes an event to its instance's log.
#[derive(Debug, Clone, Copy, Default)]
pub struct RoutedWriter;

/// One event's writer: the instance log found at event time, or stderr.
pub struct EventWriter(Option<Arc<InstanceLog>>);

impl std::io::Write for EventWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match &self.0 {
            Some(log) => {
                let _ = log.write_all(buf);
            }
            None => std::io::stderr().write_all(buf)?,
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for RoutedWriter {
    type Writer = EventWriter;

    fn make_writer(&'a self) -> Self::Writer {
        EventWriter(INSTANCE_LOG.try_with(Arc::clone).ok())
    }
}
