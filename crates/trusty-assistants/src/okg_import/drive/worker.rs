//! Reads a PDF or an Office file in a process of its own. #14482
//!
//! Why: such a file is untrusted data, and a parser can crash on it, never
//! end, or take all memory. That must cost one file and not the run.
//! What: [`Reader::text`] starts this same binary with the hidden word
//! [`VERB`] and the path of the file, without the environment of the run, and
//! takes the text from its output. The child is killed when it outlasts the
//! time limit or holds more memory than allowed. The memory is measured every
//! [`TICK`] from outside, because macOS refuses `RLIMIT_AS`. Only the exit
//! code says why there is no text, so no error can hold a line of a file.
//! [`child_exit`] is the other side.
//! Test: `tests/worker_tests.rs`, and `tests/okg_extract_document.rs` with the
//! real binary.

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncReadExt;
use trusty_common::sys_metrics::process_rss_mb;
use trusty_search::core::extract::{ExtractError, extract_text};

use super::extract::{DAMAGED, PASSWORD, TOO_LARGE};

/// The hidden word of the command line.
const VERB: &str = "extract-document";
/// How long one file may take.
const LIMIT: Duration = Duration::from_secs(60);
/// How much memory one file may take.
const MEMORY_MB: u64 = 1024;
/// How often the memory is measured.
const TICK: Duration = Duration::from_millis(20);
/// The most bytes of raw text the child hands over; an entry keeps far less.
const MOST: usize = 4 * 1024 * 1024;
/// Which exit code stands for which reason.
const CODES: [(i32, &str); 3] = [(41, DAMAGED), (42, PASSWORD), (43, TOO_LARGE)];

/// A file whose reader crashed.
pub(super) const CRASHED: &str = "broke its reader";
/// A file whose reader needed more memory than it may have.
pub(super) const TOO_HEAVY: &str = "took too much memory to read";
/// A file whose reader needed more time than it may have.
pub(super) const TOO_LONG: &str = "took too long to read";

/// Why a file gave no text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Bad {
    /// Its reader said so.
    Held(&'static str),
    /// Its reader crashed or was killed.
    Broke(&'static str),
    /// There is no reader; the file is not to blame.
    NoReader,
}

/// How the child is started, and what it may use.
#[derive(Debug, Clone)]
pub(crate) struct Reader {
    pub(super) program: PathBuf,
    pub(super) args: Vec<OsString>,
    pub(super) limit: Duration,
    pub(super) memory_mb: u64,
}

impl Reader {
    /// This binary as its own reader.
    ///
    /// # Errors
    /// When the path of the running binary is not known.
    pub(crate) fn own() -> std::io::Result<Reader> {
        Ok(Reader {
            program: std::env::current_exe()?,
            args: vec![VERB.into()],
            limit: LIMIT,
            memory_mb: MEMORY_MB,
        })
    }

    /// The raw text of the file at `path`, whose ending says its sort.
    ///
    /// Test: `a_crash_or_a_kill_costs_one_file`,
    /// `the_reader_gets_no_environment_and_gives_no_text_in_an_error`.
    pub(super) async fn text(&self, path: &Path) -> Result<String, Bad> {
        let mut child = tokio::process::Command::new(&self.program)
            .args(&self.args)
            .arg(path)
            // The keys and tokens of the run are not for a parser.
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            // A panic message can quote the file.
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| Bad::NoReader)?;
        let out = child.stdout.take().ok_or(Bad::NoReader)?;
        let pid = child.id().ok_or(Bad::NoReader)?;
        let work = async {
            let mut text = Vec::new();
            let read = out.take(MOST as u64 + 1).read_to_end(&mut text).await;
            let status = child.wait().await;
            (read.is_ok(), status.ok().and_then(|s| s.code()), text)
        };
        let heavy = async {
            while process_rss_mb(pid).is_none_or(|mb| mb <= self.memory_mb) {
                tokio::time::sleep(TICK).await;
            }
        };
        let (whole, code, text) = tokio::select! {
            done = work => done,
            () = heavy => return Err(killed(child, TOO_HEAVY).await),
            () = tokio::time::sleep(self.limit) => return Err(killed(child, TOO_LONG).await),
        };
        if code != Some(0) {
            let known = CODES.iter().find(|(c, _)| Some(*c) == code);
            return Err(known.map_or(Bad::Broke(CRASHED), |(_, why)| Bad::Held(*why)));
        }
        let text = String::from_utf8(text).ok();
        text.filter(|t| whole && t.len() <= MOST)
            .ok_or(Bad::Broke(CRASHED))
    }
}

/// End `child` and wait until it is gone.
async fn killed(mut child: tokio::process::Child, why: &'static str) -> Bad {
    // An error means that it has ended by itself.
    let _ = child.kill().await;
    Bad::Broke(why)
}

/// The exit code when `argv` asks this process to be a reader, else `None`.
///
/// What: the text goes to the standard output. The process also ends itself a
/// little after the time limit, for a run that was killed and cannot do it.
/// Test: `the_binary_reads_one_document` in `tests/okg_extract_document.rs`.
pub(crate) fn child_exit(argv: &[OsString]) -> Option<i32> {
    let [_, verb, path] = argv else {
        return None;
    };
    if verb != VERB {
        return None;
    }
    std::thread::spawn(|| {
        std::thread::sleep(LIMIT + Duration::from_secs(5));
        std::process::exit(1);
    });
    let path = PathBuf::from(path);
    let work = std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(move || raw_text(&path));
    // A panic is a crash like any other: a code that stands for no reason.
    let Some(got) = work.ok().and_then(|w| w.join().ok()) else {
        return Some(1);
    };
    let text = match got {
        Ok(text) => text,
        Err(why) => return Some(CODES.iter().find(|(_, w)| *w == why).map_or(1, |(c, _)| *c)),
    };
    let mut out = std::io::stdout().lock();
    let sent = out.write_all(text.as_bytes()).and_then(|()| out.flush());
    Some(i32::from(sent.is_err()))
}

/// The text of the file at `path`, at most [`MOST`] bytes of it.
///
/// Test: `a_pdf_or_office_file_gives_its_text_or_a_reason`.
pub(super) fn raw_text(path: &Path) -> Result<String, &'static str> {
    let mut text = extract_text(path).map_err(|e| reason(&e))?.text;
    let mut end = text.len().min(MOST);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    Ok(text)
}

/// The fixed words for an extractor's error, whose own text can hold a path.
pub(super) fn reason(e: &ExtractError) -> &'static str {
    let locked = |s: &str| s.contains("ncrypt") || s.contains("assword");
    match e {
        ExtractError::TooLarge { .. } => TOO_LARGE,
        ExtractError::Pdf(s) if locked(s) => PASSWORD,
        _ => DAMAGED,
    }
}
