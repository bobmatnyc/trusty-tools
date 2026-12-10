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

    /// Append `line` and a newline in one write.
    ///
    /// What: a file that cannot be opened or written falls back to stderr,
    /// so the line is never lost silently; the failure is named there.
    pub fn line(&self, line: &str) {
        let text = format!("{line}\n");
        self.write_all(text.as_bytes());
    }

    fn write_all(&self, bytes: &[u8]) {
        if let Some(path) = &self.path {
            let written = open_append(path).and_then(|mut f| f.write_all(bytes));
            match written {
                Ok(()) => return,
                // #12951 Fail-Open Check: the line still reaches stderr, with why.
                Err(e) => {
                    let _ = writeln!(std::io::stderr(), "log {} unwritable: {e}", path.display());
                }
            }
        }
        let _ = std::io::stderr().write_all(bytes);
    }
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
            Some(log) => log.write_all(buf),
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
