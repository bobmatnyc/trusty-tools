//! The host side of the converter worker: a pool of worker processes.
//!
//! Why: PDF, Office, HTML and email conversion runs in the separate
//! `trusty-summarizer-convert` process (plan section 3), so a parser crash,
//! hang or runaway output costs one file and the batch goes on.
//!
//! What: [`WorkerConverter`] is a [`Converter`] that keeps up to
//! `convert.workers` processes alive and reuses each one for many files, so
//! a batch pays start-up once per process, not once per file. Each request
//! has a time limit and a response-size limit. A process that crashes, times
//! out or exceeds the size limit is killed and dropped, and one that reaches
//! its memory limit ends itself ([`crate::worker::memory_limit`]); the file
//! gets an [`Error::Worker`] naming the failure, and the next file starts a
//! fresh process. A healthy process goes back to the pool, unless it still holds
//! more than 64 MiB after its answer (`crate::worker::memory`): then it is
//! ended and the next file starts a fresh one. #13950: when this
//! process itself is killed, none of that runs; the worker then ends itself
//! ([`crate::worker::watch`]).
//! Test: `workers/summarizer-convert/tests/worker.rs`; `mod tests` here

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::config::ConvertConfig;
use crate::convert::{ConvertInput, Converter, Converters};
use crate::error::{Error, Result, WorkerFailure};
use crate::worker::memory::MemoryWatch;
use crate::worker::memory_limit::{MEMORY_LIMIT_ENV, MEMORY_LIMIT_EXIT};
use crate::worker::proto::{
    BUILD_NAME, CONVERTER_NAME, DEPTH_LIMIT, HOST_CONVERTER_NAME, HOST_MARKDOWN_CONVERTER_NAME,
    Hello, OutputKind, Request, Response, WORKER_BIN, build_of,
};

/// The formats the worker converts.
#[cfg(not(feature = "xberg14"))]
pub const WORKER_FORMATS: &[&str] = &["pdf", "docx", "pptx", "html", "htm", "eml"];
/// The formats the worker converts; the Xberg 1.4 build adds `xlsx`.
#[cfg(feature = "xberg14")]
pub const WORKER_FORMATS: &[&str] = &["pdf", "docx", "pptx", "html", "htm", "eml", "xlsx"];

/// Environment variable naming the worker binary.
pub const WORKER_ENV: &str = "TRUSTY_SUMMARIZER_CONVERT";

/// Bytes of the worker's stderr kept for a crash message.
const STDERR_TAIL: usize = 2048;

/// Finds the worker binary.
///
/// Why: it must be found from `cargo run`/`cargo test` and from two
/// installed binaries side by side, with no setup.
/// What: in order, `configured`, then `$TRUSTY_SUMMARIZER_CONVERT`, then the
/// directory holding the running executable, then that directory's parent
/// when it is cargo's `deps` directory (a test binary), then each `PATH`
/// entry. A named path (the first two) must exist; otherwise the error lists
/// every place looked and the install command ([`WORKER_INSTALL`]).
/// Test: `workers/summarizer-convert/tests/worker.rs` (missing_worker_is_an_error_record,
/// worker_is_found_beside_the_executable)
pub fn locate_worker(configured: Option<&Path>) -> std::result::Result<PathBuf, String> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_path_buf));
    locate_worker_from(configured, exe_dir.as_deref())
}

/// [`locate_worker`] with the running executable's directory supplied.
///
/// Why (#13001): an integration test in another package cannot control
/// `current_exe()`; under Cargo build-dir layout v2 the test binary is not
/// in `deps/`. The test passes the real artifact directory instead. It is
/// `pub` and `#[doc(hidden)]` only because that test is outside this crate.
/// What: the whole search of [`locate_worker`], with `exe_dir` standing in
/// for the directory of `current_exe()`; `None` skips the beside-the-exe
/// step.
/// Test: `workers/summarizer-convert/tests/worker.rs`
/// (worker_is_found_beside_the_executable)
#[doc(hidden)]
pub fn locate_worker_from(
    configured: Option<&Path>,
    exe_dir: Option<&Path>,
) -> std::result::Result<PathBuf, String> {
    let named = configured
        .map(Path::to_path_buf)
        .or_else(|| std::env::var_os(WORKER_ENV).map(PathBuf::from));
    if let Some(path) = named {
        return if path.is_file() {
            Ok(path)
        } else {
            Err(format!("{} does not exist", path.display()))
        };
    }
    let file = format!("{WORKER_BIN}{}", std::env::consts::EXE_SUFFIX);
    let mut dirs = Vec::new();
    if let Some(dir) = exe_dir.map(Path::to_path_buf) {
        if dir.file_name().is_some_and(|n| n == "deps")
            && let Some(up) = dir.parent()
        {
            dirs.push(up.to_path_buf());
        }
        dirs.insert(0, dir);
    }
    if let Some(path) = std::env::var_os("PATH") {
        // #13967: an installed binary's own dir is usually on PATH too; look
        // (and report) each directory once.
        for dir in std::env::split_paths(&path) {
            if !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
    }
    if let Some(found) = dirs.iter().map(|d| d.join(&file)).find(|p| p.is_file()) {
        return Ok(found);
    }
    Err(not_found(&file, &dirs))
}

/// The command that installs the worker from crates.io (#13967).
pub const WORKER_INSTALL: &str = "cargo install --locked trusty-summarizer-convert";

/// Why (#13967): a `cargo install`ed library or CLI with no worker must say
/// how to get one, not only where it looked.
/// What: the not-found message, naming every directory searched and
/// [`WORKER_INSTALL`].
/// Test: `not_found_names_the_install_command`; trusty-markdown
/// `tests/cli.rs` (no_worker_anywhere_names_the_install_command)
fn not_found(file: &str, dirs: &[PathBuf]) -> String {
    let looked: Vec<String> = dirs.iter().map(|d| d.display().to_string()).collect();
    format!(
        "`{file}` not found beside the executable or on PATH (looked in {}); install it with `{WORKER_INSTALL}`, or set convert.worker or {WORKER_ENV}",
        looked.join(", ")
    )
}

/// What a caller does when no worker can serve a document (#12470): the
/// agent fallback in BASE-AGENT, "Read Long Documents".
pub const MISSING_FALLBACK: &str = "read the document directly";

/// The `worker_missing` error for `why`, naming [`MISSING_FALLBACK`].
fn missing(why: &str) -> Error {
    Error::Worker {
        failure: WorkerFailure::Missing,
        message: format!("{why}; until a worker is installed, {MISSING_FALLBACK}"),
    }
}

/// Checks that a worker can serve documents, before any is converted.
///
/// Why (#12470): the Read hook and an install check must know whether PDF
/// and Office files will convert; a located binary of another build still
/// fails every file, so finding it is not enough.
/// What: locates the worker as [`WorkerConverter::new`] does, starts it and
/// checks its hello within `convert.start_timeout_ms`, then stops it.
/// Returns its path, or the [`Error::Worker`] every file would get.
/// Test: `absent_worker_names_the_read_directly_fallback`;
/// `workers/summarizer-convert/tests/release_layout.rs` (the release layout)
pub fn probe(config: &ConvertConfig) -> Result<PathBuf> {
    let program = locate_worker(config.worker.as_deref()).map_err(|m| missing(&m))?;
    // Dropping the process kills it; only the hello matters here.
    Process::start(&program, config, OutputKind::Plain)?;
    Ok(program)
}

/// A [`Converter`] backed by a pool of worker processes.
///
/// Thread-safe: concurrent `convert` calls use different processes, up to
/// `convert.workers`; further calls wait for a free one.
pub struct WorkerConverter {
    program: std::result::Result<PathBuf, String>,
    limits: ConvertConfig,
    pool: Mutex<Pool>,
    freed: Condvar,
    next_id: AtomicU64,
    output: OutputKind,
    memory: MemoryWatch,
}

#[derive(Default)]
struct Pool {
    idle: Vec<Process>,
    live: usize,
}

impl std::fmt::Debug for WorkerConverter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerConverter")
            .field("program", &self.program)
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}

impl WorkerConverter {
    /// A converter using the worker [`locate_worker`] finds for `config`. A
    /// missing worker is not an error here: each file then gets a
    /// `worker_missing` record, so text files in the batch still work.
    pub fn new(config: &ConvertConfig) -> Self {
        Self::with_output(config, OutputKind::Plain)
    }

    /// Why (#13950): `trusty-markdown` reuses this pool and its limits for
    /// Markdown; the summarizer keeps [`WorkerConverter::new`] (plain).
    /// What: [`WorkerConverter::new`] whose requests ask for `output`. A
    /// worker whose hello does not list `output` is refused at start (#13965),
    /// and one that answers another kind fails the file; either way it is a
    /// protocol error, so plain text is never passed off as Markdown.
    /// Test: `workers/summarizer-convert/tests/markdown.rs`,
    /// `tests/worker_protocol.rs`
    pub fn with_output(config: &ConvertConfig, output: OutputKind) -> Self {
        WorkerConverter {
            program: locate_worker(config.worker.as_deref()),
            limits: config.clone(),
            pool: Mutex::new(Pool::default()),
            freed: Condvar::new(),
            next_id: AtomicU64::new(0),
            output,
            memory: MemoryWatch::default(),
        }
    }

    /// Registers one shared converter for every [`WORKER_FORMATS`] entry.
    pub fn register(converters: &mut Converters, config: &ConvertConfig) {
        let shared: Arc<dyn Converter> = Arc::new(WorkerConverter::new(config));
        for format in WORKER_FORMATS {
            converters.register(format, Arc::clone(&shared));
        }
    }

    /// The worker path in use, or why none was found.
    pub fn program(&self) -> std::result::Result<&Path, &str> {
        self.program.as_deref().map_err(String::as_str)
    }

    fn timeout(&self) -> Duration {
        Duration::from_millis(self.limits.timeout_ms)
    }

    /// Takes an idle process, or starts one when fewer than
    /// `convert.workers` are alive, or waits for one to be returned.
    fn acquire(&self) -> Result<Process> {
        let program = self.program.as_ref().map_err(|m| missing(m.as_str()))?;
        let mut pool = self.pool.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            if let Some(p) = pool.idle.pop() {
                return Ok(p);
            }
            if pool.live < self.limits.workers {
                pool.live += 1;
                drop(pool);
                let started = Process::start(program, &self.limits, self.output);
                if started.is_err() {
                    self.release(None);
                }
                return started;
            }
            pool = self.freed.wait(pool).unwrap_or_else(|p| p.into_inner());
        }
    }

    /// Returns a healthy process to the pool, or forgets an ended one.
    fn release(&self, process: Option<Process>) {
        let mut pool = self.pool.lock().unwrap_or_else(|p| p.into_inner());
        match process {
            Some(p) => pool.idle.push(p),
            None => pool.live -= 1,
        }
        drop(pool);
        self.freed.notify_one();
    }
}

impl Converter for WorkerConverter {
    fn name(&self) -> &str {
        match self.output {
            OutputKind::Plain => HOST_CONVERTER_NAME,
            OutputKind::Markdown => HOST_MARKDOWN_CONVERTER_NAME,
        }
    }

    fn caches_text(&self) -> bool {
        true
    }

    fn convert(&self, input: &ConvertInput<'_>) -> Result<String> {
        let mut process = self.acquire()?;
        let request = Request {
            id: self.next_id.fetch_add(1, Ordering::Relaxed),
            format: input.format.to_string(),
            len: input.bytes.len() as u64,
            output: self.output,
        };
        let outcome = process.request(&request, input.bytes, self.timeout());
        let healthy = !matches!(outcome, Err(Error::Worker { .. }));
        // #14377: a worker that kept too much memory is ended, not reused.
        if healthy && !self.memory.outgrown(process.child.id()) {
            self.release(Some(process));
        } else {
            process.kill();
            self.release(None);
        }
        let text = strip_style_labels(&outcome?);
        if text.trim().is_empty() {
            return Err(Error::NoText {
                converter: self.name().into(),
            });
        }
        Ok(text)
    }
}

/// Removes the ` (style_name: …)` labels Xberg appends to DOCX paragraphs,
/// e.g. `Survey (style_name: heading 1)` becomes `Survey`. Edits stay
/// within a line, so line numbers do not move.
///
/// Test: `style_labels_are_removed_within_lines`
pub(crate) fn strip_style_labels(text: &str) -> String {
    const OPEN: &str = "(style_name:";
    if !text.contains(OPEN) {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(OPEN) {
        let close = rest[at..].find([')', '\n']);
        match close {
            Some(off) if rest.as_bytes()[at + off] == b')' => {
                out.push_str(rest[..at].trim_end_matches([' ', '\t']));
                rest = &rest[at + off + 1..];
            }
            _ => {
                // Unclosed on this line: not a label; keep it.
                out.push_str(&rest[..at + OPEN.len()]);
                rest = &rest[at + OPEN.len()..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// What the stdout reader thread saw.
enum Line {
    /// One complete line, newline included.
    Full(Vec<u8>),
    /// A line longer than the size limit; the reader stopped.
    TooLong,
    /// End of output, possibly after a partial line, or a read error.
    End,
}

/// One running worker.
struct Process {
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<Line>,
    stderr: Arc<Mutex<Vec<u8>>>,
    stderr_reader: Option<std::thread::JoinHandle<()>>,
    memory_limit_mb: u64,
}

impl Process {
    /// Starts the worker and checks its hello line: this build and protocol,
    /// and (#13965) `want` among the outputs it serves.
    fn start(program: &Path, limits: &ConvertConfig, want: OutputKind) -> Result<Process> {
        let timeout = Duration::from_millis(limits.start_timeout_ms);
        let max_line = limits.max_output_bytes;
        let fail = |failure, message: String| Error::Worker { failure, message };
        let mut child = Command::new(program)
            .env(MEMORY_LIMIT_ENV, limits.memory_limit_mb.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                fail(
                    WorkerFailure::Spawn,
                    format!("cannot start {}: {e}", program.display()),
                )
            })?;
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(fail(
                WorkerFailure::Spawn,
                "worker pipes unavailable".into(),
            ));
        };
        let (tx, lines) = channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut buf = Vec::new();
                let read = (&mut reader).take(max_line + 1).read_until(b'\n', &mut buf);
                let line = match read {
                    Ok(_) if buf.ends_with(b"\n") => Line::Full(buf),
                    Ok(_) if buf.len() as u64 > max_line => Line::TooLong,
                    _ => Line::End,
                };
                let last = !matches!(line, Line::Full(_));
                if tx.send(line).is_err() || last {
                    return;
                }
            }
        });
        let tail = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&tail);
        let stderr_reader = std::thread::spawn(move || {
            let mut stderr = stderr;
            let mut chunk = [0u8; 1024];
            while let Ok(n @ 1..) = stderr.read(&mut chunk) {
                let mut t = sink.lock().unwrap_or_else(|p| p.into_inner());
                t.extend_from_slice(&chunk[..n]);
                let excess = t.len().saturating_sub(STDERR_TAIL);
                t.drain(..excess);
            }
        });
        let mut process = Process {
            child,
            stdin,
            lines,
            stderr: tail,
            stderr_reader: Some(stderr_reader),
            memory_limit_mb: limits.memory_limit_mb,
        };
        let hello = match process.next_line(Instant::now() + timeout, "start") {
            Ok(line) => line,
            Err(e) => {
                process.kill();
                return Err(e);
            }
        };
        let refusal = match serde_json::from_slice::<Hello>(&hello) {
            Ok(h) if h.same_build() && h.serves(want) => return Ok(process),
            // #13965: a 0.2.2 worker would answer a Markdown request with
            // plain text; refuse it before any document is sent.
            Ok(h) if h.same_build() => format!(
                "{} reports converter `{}` protocol {} serving {:?}, not the {want:?} output asked for; \
                 a worker older than this host (trusty-summarizer 0.2.2 or earlier) serves plain text only",
                program.display(),
                h.converter,
                h.protocol,
                h.outputs
            ),
            other => {
                let got = match other {
                    Ok(h) => format!(
                        "converter `{}` protocol {} ({})",
                        h.converter,
                        h.protocol,
                        build_of(&h.converter)
                    ),
                    Err(e) => format!("an unreadable hello ({e})"),
                };
                format!(
                    "{} reports {got}; this host is the {BUILD_NAME} and expects converter `{CONVERTER_NAME}`",
                    program.display()
                )
            }
        };
        process.kill();
        Err(fail(WorkerFailure::Protocol, refusal))
    }

    /// Sends one document and waits for its answer.
    ///
    /// Errors: [`Error::Worker`] when the process is no longer usable
    /// (crash, timeout, oversize or garbled answer); [`Error::DepthLimit`] or
    /// [`Error::Conversion`] when the worker answered with an error and stays usable.
    fn request(&mut self, req: &Request, bytes: &[u8], timeout: Duration) -> Result<String> {
        let deadline = Instant::now() + timeout;
        let mut header = serde_json::to_vec(req).map_err(|e| Error::Worker {
            failure: WorkerFailure::Protocol,
            message: e.to_string(),
        })?;
        header.push(b'\n');
        let line = std::thread::scope(|scope| {
            let stdin = &mut self.stdin;
            // A writer thread, so a worker that stops reading cannot block
            // the time limit. Its own errors (a broken pipe after a crash)
            // are reported through the reader side.
            scope.spawn(move || {
                let _ = stdin
                    .write_all(&header)
                    .and_then(|()| stdin.write_all(bytes))
                    .and_then(|()| stdin.flush());
            });
            let line = Self::wait_line(&self.lines, deadline);
            if matches!(line, Err(Waited::TimedOut | Waited::TooLong)) {
                // Unblocks the writer before the scope joins it. A crashed
                // worker needs no kill: its closed pipe fails the write.
                let _ = self.child.kill();
            }
            line
        });
        let line = match line {
            Ok(line) => line,
            Err(Waited::TimedOut) => {
                return Err(self.failure(WorkerFailure::Timeout, timeout, "convert"));
            }
            Err(Waited::TooLong) => {
                return Err(self.failure(WorkerFailure::OutputTooLarge, timeout, "convert"));
            }
            Err(Waited::Ended) => {
                return Err(self.failure(WorkerFailure::Crashed, timeout, "convert"));
            }
        };
        let response: Response = serde_json::from_slice(&line).map_err(|e| Error::Worker {
            failure: WorkerFailure::Protocol,
            message: format!("unreadable answer: {e}"),
        })?;
        if response.id() != req.id {
            return Err(Error::Worker {
                failure: WorkerFailure::Protocol,
                message: format!(
                    "answer for request {} while waiting for {}",
                    response.id(),
                    req.id
                ),
            });
        }
        match (response, req.output) {
            (Response::Ok { text, .. }, OutputKind::Plain)
            | (Response::Markdown { text, .. }, OutputKind::Markdown) => Ok(text),
            // #13950: a worker that predates Markdown answers `ok`. #13965:
            // the hello check refuses one that says so; this catches one that
            // lists Markdown and still answers plain.
            (Response::Ok { .. } | Response::Markdown { .. }, want) => Err(Error::Worker {
                failure: WorkerFailure::Protocol,
                message: format!(
                    "the worker did not answer the {want:?} output asked for; \
                     a worker older than this host answers every request as plain text"
                ),
            }),
            // #14378: its own kind, since the caller can tell the page is at fault.
            (Response::Error { kind, message, .. }, _) if kind == DEPTH_LIMIT => {
                Err(Error::DepthLimit {
                    converter: CONVERTER_NAME.into(),
                    message,
                })
            }
            (Response::Error { kind, message, .. }, _) => Err(Error::Conversion {
                converter: CONVERTER_NAME.into(),
                message: format!("{kind}: {message}"),
            }),
        }
    }

    fn wait_line(
        lines: &Receiver<Line>,
        deadline: Instant,
    ) -> std::result::Result<Vec<u8>, Waited> {
        let left = deadline.saturating_duration_since(Instant::now());
        match lines.recv_timeout(left) {
            Ok(Line::Full(line)) => Ok(line),
            Ok(Line::TooLong) => Err(Waited::TooLong),
            Ok(Line::End) | Err(RecvTimeoutError::Disconnected) => Err(Waited::Ended),
            Err(RecvTimeoutError::Timeout) => Err(Waited::TimedOut),
        }
    }

    /// The next stdout line during start-up.
    fn next_line(&mut self, deadline: Instant, during: &str) -> Result<Vec<u8>> {
        let timeout = deadline.saturating_duration_since(Instant::now());
        Self::wait_line(&self.lines, deadline).map_err(|w| {
            let failure = match w {
                Waited::TimedOut => WorkerFailure::Timeout,
                Waited::TooLong => WorkerFailure::OutputTooLarge,
                Waited::Ended => WorkerFailure::Crashed,
            };
            self.failure(failure, timeout, during)
        })
    }

    /// Kills the process and describes `failure`, with the exit status and
    /// the end of its stderr for a crash.
    fn failure(&mut self, mut failure: WorkerFailure, timeout: Duration, during: &str) -> Error {
        let message = match failure {
            WorkerFailure::Timeout => format!(
                "no answer within the {} ms limit during {during}; worker killed",
                timeout.as_millis()
            ),
            WorkerFailure::OutputTooLarge => {
                "answer over the convert.max_output_bytes limit; worker killed".to_string()
            }
            _ => {
                let status = self.exit_status();
                // The process has exited, so its stderr is closed and the
                // reader thread ends after the last bytes.
                if let Some(reader) = self.stderr_reader.take() {
                    let _ = reader.join();
                }
                let tail = self.stderr.lock().unwrap_or_else(|p| p.into_inner());
                let tail = String::from_utf8_lossy(&tail);
                let tail = tail.trim();
                // #14382: the status was collected above; this reads it again.
                if matches!(self.child.try_wait(), Ok(Some(s)) if s.code() == Some(MEMORY_LIMIT_EXIT))
                {
                    failure = WorkerFailure::MemoryLimit;
                    format!(
                        "more memory needed during {during} than the convert.memory_limit_mb limit of {} MB; the worker stopped",
                        self.memory_limit_mb
                    )
                } else if tail.is_empty() {
                    format!("worker exited during {during}: {status}")
                } else {
                    format!("worker exited during {during}: {status}; stderr: {tail}")
                }
            }
        };
        self.kill();
        Error::Worker { failure, message }
    }

    /// The exit status of a process whose stdout has closed. One that is
    /// still running a second later is killed, and that is reported.
    fn exit_status(&mut self) -> String {
        let until = Instant::now() + Duration::from_secs(1);
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => return status.to_string(),
                Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(5)),
                Ok(None) => {
                    self.kill();
                    return "closed its output and was killed".into();
                }
                Err(e) => return format!("unknown status ({e})"),
            }
        }
    }

    fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.kill();
    }
}

enum Waited {
    TimedOut,
    TooLong,
    Ended,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::worker::memory::{RECYCLE_ABOVE, held_bytes};
    #[cfg(unix)]
    use std::io;

    #[test]
    fn style_labels_are_removed_within_lines() {
        let t = "Harbor Lights Survey (style_name: heading 1)\nBody text (style_name: Normal).\nkeep (style_name: open\n";
        assert_eq!(
            strip_style_labels(t),
            "Harbor Lights Survey\nBody text.\nkeep (style_name: open\n"
        );
        assert_eq!(strip_style_labels("plain\n"), "plain\n");
    }

    #[test]
    fn not_found_names_the_install_command() {
        let m = not_found(WORKER_BIN, &[PathBuf::from("/a"), PathBuf::from("/b")]);
        assert!(m.contains("(looked in /a, /b)"), "{m}");
        assert!(
            m.contains("`cargo install --locked trusty-summarizer-convert`"),
            "{m}"
        );
    }

    /// A converter of one stand-in worker (`tests/fixtures`), which answers
    /// `<its process id> <document>`, with the threshold and reading given.
    #[cfg(unix)]
    fn stand_in(above: u64, held: fn(u32) -> io::Result<u64>) -> WorkerConverter {
        let worker = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/stand_in_worker.sh"
        );
        let config = ConvertConfig {
            worker: Some(worker.into()),
            workers: 1,
            ..ConvertConfig::default()
        };
        WorkerConverter {
            memory: MemoryWatch {
                above,
                held,
                ..MemoryWatch::default()
            },
            ..WorkerConverter::new(&config)
        }
    }

    /// Converts `doc`, checks the answer and returns the worker's process id.
    #[cfg(unix)]
    fn pid_for(converter: &WorkerConverter, doc: &str) -> i32 {
        let answer = converter
            .convert(&ConvertInput {
                path: Path::new("a.html"),
                bytes: doc.as_bytes(),
                format: "html",
            })
            .unwrap();
        let (pid, text) = answer.split_once(' ').unwrap();
        assert_eq!(text, doc);
        pid.parse().unwrap()
    }

    #[cfg(unix)]
    fn is_running(pid: i32) -> bool {
        // SAFETY: signal 0 sends nothing; it only checks that `pid` exists.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    /// The real reading against a one-byte threshold. Each process is ended
    /// and collected before its answer is returned.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_worker_above_the_threshold_is_replaced_and_its_process_ends() {
        let converter = stand_in(1, held_bytes);
        let first = pid_for(&converter, "one");
        assert!(!is_running(first), "{first} was left running");
        let second = pid_for(&converter, "two");
        assert_ne!(first, second);
        assert!(!is_running(second), "{second} was left running");
        let pool = converter.pool.lock().unwrap();
        assert_eq!((pool.live, pool.idle.len()), (0, 0));
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_worker_below_the_threshold_is_kept() {
        let converter = stand_in(RECYCLE_ABOVE, held_bytes);
        let first = pid_for(&converter, "one");
        assert_eq!(first, pid_for(&converter, "two"));
        assert!(is_running(first));
    }

    /// 40 documents that each leave 0.5 MB or more behind, against 8 MB: between
    /// documents the worker stays at or below it, and serves several of them.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn many_documents_keep_the_idle_worker_at_or_below_the_threshold() {
        const LIMIT: u64 = 8 << 20;
        let converter = stand_in(LIMIT, held_bytes);
        let mut pids = std::collections::BTreeSet::new();
        for n in 0..40 {
            pids.insert(pid_for(&converter, "grow"));
            for idle in &converter.pool.lock().unwrap().idle {
                let held = held_bytes(idle.child.id()).unwrap();
                // 64 KiB: the shell may still move after the host's reading.
                assert!(
                    held <= LIMIT + (64 << 10),
                    "{held} bytes after document {n}"
                );
            }
        }
        assert!((2..40).contains(&pids.len()), "{} workers", pids.len());
    }

    /// Replacing one slot's worker leaves the other slot's in use.
    #[cfg(unix)]
    #[test]
    fn replacing_one_worker_leaves_the_other_slot_alone() {
        static BIG: AtomicU64 = AtomicU64::new(0);
        let mut converter = stand_in(1, |pid| {
            Ok(2 * u64::from(u64::from(pid) == BIG.load(Ordering::Relaxed)))
        });
        converter.limits.workers = 2;
        let (a, b) = (converter.acquire().unwrap(), converter.acquire().unwrap());
        let (kept, big) = (a.child.id() as i32, b.child.id() as i32);
        BIG.store(big as u64, Ordering::Relaxed);
        converter.release(Some(a));
        converter.release(Some(b));
        assert_eq!(pid_for(&converter, "one"), big);
        assert!(!is_running(big));
        assert_eq!(pid_for(&converter, "two"), kept);
        assert!(is_running(kept));
        assert_eq!(converter.pool.lock().unwrap().live, 1);
    }

    /// #14382: in both outputs a document over the memory limit is one named
    /// error with nothing of the partial answer, the stopped worker's memory is
    /// not read, and the next document gets a new worker.
    #[cfg(unix)]
    #[test]
    fn a_document_over_the_memory_limit_is_one_error_and_the_next_converts() {
        static READINGS: AtomicU64 = AtomicU64::new(0);
        for output in [OutputKind::Plain, OutputKind::Markdown] {
            READINGS.store(0, Ordering::Relaxed);
            let mut converter = stand_in(1, |_| {
                READINGS.fetch_add(1, Ordering::Relaxed);
                Ok(0)
            });
            converter.output = output;
            converter.limits.memory_limit_mb = 7;
            converter.limits.workers = 2;
            let other = converter.acquire().unwrap();
            let first = pid_for(&converter, "one");
            let error = converter
                .convert(&ConvertInput {
                    path: Path::new("a.pdf"),
                    bytes: b"limit",
                    format: "pdf",
                })
                .unwrap_err();
            assert_eq!(error.kind(), "worker_memory_limit", "{output:?}: {error}");
            let text = error.to_string();
            assert!(text.contains("memory_limit_mb limit of 7 MB"), "{text}");
            assert!(!text.contains("part"), "{text}");
            assert_eq!(READINGS.load(Ordering::Relaxed), 1);
            assert!(!is_running(first), "{first} was left running");
            assert_ne!(pid_for(&converter, "two"), first);
            assert!(is_running(other.child.id() as i32));
            assert_eq!(converter.pool.lock().unwrap().live, 2);
        }
    }

    /// #14378: in both outputs HTML past the nesting limit is its own named
    /// error, not `conversion_failed`, and the worker that said so is kept.
    #[cfg(unix)]
    #[test]
    fn a_page_over_the_depth_limit_is_a_named_error_and_the_worker_is_kept() {
        for output in [OutputKind::Plain, OutputKind::Markdown] {
            let mut converter = stand_in(RECYCLE_ABOVE, |_| Ok(0));
            converter.output = output;
            let first = pid_for(&converter, "one");
            let error = converter
                .convert(&ConvertInput {
                    path: Path::new("a.html"),
                    bytes: b"deep",
                    format: "html",
                })
                .unwrap_err();
            assert_eq!(error.kind(), "depth_limit", "{output:?}: {error}");
            assert!(error.to_string().contains("1024 levels"), "{error}");
            assert_eq!(pid_for(&converter, "two"), first);
        }
    }

    /// #14382: a library caller's own [`ConvertConfig`] reaches the worker.
    #[cfg(unix)]
    #[test]
    fn the_worker_is_started_with_the_memory_limit() {
        for (set, want) in [(None, "512"), (Some(7), "7")] {
            let mut converter = stand_in(RECYCLE_ABOVE, |_| Ok(0));
            if let Some(mb) = set {
                converter.limits.memory_limit_mb = mb;
            }
            let answer = converter
                .convert(&ConvertInput {
                    path: Path::new("a.html"),
                    bytes: b"setting",
                    format: "html",
                })
                .unwrap();
            assert_eq!(answer.split_once(' ').unwrap().1, want);
        }
    }

    /// Runs itself again in a child process, whose stderr it reads.
    #[cfg(unix)]
    #[test]
    fn an_unreadable_figure_keeps_the_worker_and_warns_once() {
        const CHILD: &str = "TRUSTY_SUMMARIZER_TEST_UNREADABLE";
        if std::env::var_os(CHILD).is_some() {
            let converter = stand_in(1, |_| Err(io::Error::other("no figure")));
            assert_eq!(pid_for(&converter, "one"), pid_for(&converter, "two"));
            return;
        }
        let name = "worker::host::tests::an_unreadable_figure_keeps_the_worker_and_warns_once";
        let run = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&run.stderr);
        assert!(run.status.success(), "{stderr}");
        let warning = "cannot read the converter worker's memory use (no figure)";
        assert_eq!(stderr.matches(warning).count(), 1, "{stderr}");
    }
}
