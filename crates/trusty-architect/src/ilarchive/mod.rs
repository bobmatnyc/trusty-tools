//! The port of `il-archive.py`: Intent Ledger items go to memory, then leave the ledger (#12294 W3e-2).
//!
//! Why: archiving must follow one deterministic order with fixed failure
//! rules: memory is written first, and an item leaves the dashboard store
//! or `archive.jsonl` only after its memory note was written.
//! What: three verbs, as the script has them. `dashboard retire --prefix P
//! [--keep-free N]` and `dashboard prune [--days N]` ([`dashboard`]) pick
//! items from the dashboard store, write them in notes of at most
//! [`NOTE_MAX`] characters with `trusty-memory note` (or
//! `IL_ARCHIVE_MEMORY_CMD`) per palace, then delete each item at its
//! version. `pm-ledger prune --project DIR [--days N]` ([`ledger`]) moves
//! `archive.jsonl` lines closed at least N days ago to memory, then to
//! `archive-<YYYYMM>.jsonl`. [`cli::run`] is the command line.
//!
//! Departures from the script, each marked `// #12294:` at its site:
//! - a `local/projects/<name>.md` that exists but cannot be read is an
//!   error before any write (the script reads it as "no palace line" and
//!   routes the items to the Architect's palace, or keeps them silently);
//! - an `archive.jsonl` that exists but cannot be read is an error, exit 1
//!   (the script reads it as empty and reports success);
//! - an archive item whose `id` or `kind` is not a string is an error
//!   before any write (the script crashes at the same point);
//! - a default path (store root, projects dir, Architect config) with no
//!   Architect checkout and no variable or option refuses, exit 1;
//! - the ledger lock waits at most [`crate::il::store::LOCK_WAIT`] (the
//!   script blocks forever), and `log.jsonl` gets the il port's one-write
//!   append, which repairs a torn tail first;
//! - an error the script lets escape as a traceback prints one
//!   `error: ...` line and exits 1;
//! - a dashboard note's items are counted by item, not by the body's lines
//!   (the script re-splits the body, so a line break in `created` makes one
//!   note take, and delete, the next note's first item before that note is
//!   written).
//!
//! Known gap: the palace-line pattern matches ASCII letters only (Python's
//! `re.I` also folds a few non-ASCII letters such as the Kelvin sign).
//! Test: `tests/ilarchive_parity.rs` (the frozen script's goldens) and
//! `tests/ilarchive_fail_closed.rs`.

pub mod cli;
mod dashboard;
mod ledger;

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::pyjson_load::PyValue;
use crate::pystr::{collapse_space, is_space, py_repr, splitlines, strip};
use crate::pyval::{py_str, truthy};

/// The most characters one memory note holds (`NOTE_MAX`).
pub const NOTE_MAX: usize = 9000;
/// A longer line is cut to this many characters (`LINE_MAX`).
const LINE_MAX: usize = 2000;
/// The Architect's palace when the config names none (`DEFAULT_PALACE`).
pub const DEFAULT_PALACE: &str = "supervisor";
/// `write_note`'s `timeout=120`.
const NOTE_TIMEOUT: Duration = Duration::from_secs(120);

/// A failed step; the CLI prints `error: <text>` and exits with the code.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ArchiveError {
    /// `ArchiveError`: a memory write failed (exit 1, nothing deleted for that note).
    #[error("{0}")]
    Memory(String),
    /// Any other failure (exit 1).
    #[error("{0}")]
    Other(String),
}

/// `one_line(s)`: `" ".join(str(s or "").split())`.
pub(crate) fn one_line(v: Option<&PyValue>) -> String {
    match v {
        Some(v) if truthy(v) => collapse_space(&py_str(v)),
        _ => String::new(),
    }
}

/// The first `n` characters of `s` (`s[:n]`).
pub(crate) fn chars(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// `project_of(session)`: `tm-` and a trailing `-<digits>` removed.
fn project_of(session: &str) -> String {
    let s = session.strip_prefix("tm-").unwrap_or(session);
    match s.rfind('-') {
        Some(i) if i + 1 < s.len() && s[i + 1..].bytes().all(|b| b.is_ascii_digit()) => {
            s[..i].to_owned()
        }
        _ => s.to_owned(),
    }
}

/// `PALACE_RE` on one line: the palace name, if the line names one.
fn palace_in(line: &str) -> Option<&str> {
    let rest = line.trim_start_matches(is_space);
    let rest = rest.strip_prefix(['-', '*']).unwrap_or(rest);
    let rest = rest.trim_start_matches(is_space);
    const KEY: &str = "trusty-memory palace:";
    let head = rest.get(..KEY.len())?;
    if !head.eq_ignore_ascii_case(KEY) {
        return None;
    }
    let rest = rest[KEY.len()..].trim_start_matches(is_space);
    let end = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        .unwrap_or(rest.len());
    let (name, tail) = rest.split_at(end);
    let first_ok = name
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric());
    (first_ok && tail.chars().all(is_space)).then_some(name)
}

/// `palace_line(name, projects_dir)`: the palace `<projects_dir>/<name>.md` names.
///
/// # Errors
/// #12294: a file that exists but cannot be read (the script reads it as no line).
fn palace_line(name: &str, projects_dir: &Path) -> Result<Option<String>, ArchiveError> {
    let path = projects_dir.join(format!("{name}.md"));
    let text = match std::fs::read(&path) {
        Ok(b) => String::from_utf8(b)
            .map_err(|_| ArchiveError::Other(format!("{} is not UTF-8 text", path.display())))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        // #12294: an unreadable palace file is an error, never "no palace line".
        Err(e) => {
            return Err(ArchiveError::Other(format!(
                "cannot read {}: {}",
                path.display(),
                crate::writers::errno_text(&e, &path.to_string_lossy())
            )));
        }
    };
    Ok(text
        .split_inclusive('\n')
        .filter_map(palace_in)
        .find(|p| !p.eq_ignore_ascii_case("none"))
        .map(str::to_owned))
}

/// `palace_for_session(session, projects_dir, home)`: `(palace, how)`.
fn palace_for_session(
    session: Option<&PyValue>,
    projects_dir: &Path,
    home: &str,
    architect: &str,
) -> Result<(String, String), ArchiveError> {
    let s = match session {
        Some(v) if truthy(v) => py_str(v),
        _ => String::new(),
    };
    if s.is_empty() || s == architect {
        return Ok((home.to_owned(), "architect/blank session".into()));
    }
    let name = project_of(&s);
    let found = if name.is_empty() {
        None
    } else {
        palace_line(&name, projects_dir)?
    };
    Ok(match found {
        Some(p) => (p, format!("local/projects/{name}.md")),
        None => (
            home.to_owned(),
            format!("default (no palace line for project {name})"),
        ),
    })
}

/// `batch_lines(lines, limit)`: bodies of at most `limit` characters.
fn batch_lines(lines: &[String], limit: usize) -> Vec<String> {
    batch_counted(lines, limit)
        .into_iter()
        .map(|(body, _)| body)
        .collect()
}

/// [`batch_lines`] with the number of `lines` each body holds.
fn batch_counted(lines: &[String], limit: usize) -> Vec<(String, usize)> {
    let mut out = Vec::new();
    let mut cur: Vec<String> = Vec::new();
    let mut size = 0;
    for x in lines {
        let line = if x.chars().count() <= LINE_MAX {
            x.clone()
        } else {
            format!("{}...", chars(x, LINE_MAX - 3))
        };
        let len = line.chars().count();
        if !cur.is_empty() && size + len + 1 > limit {
            out.push((cur.join("\n"), cur.len()));
            cur.clear();
            size = 0;
        }
        cur.push(line);
        size += len + 1;
    }
    if !cur.is_empty() {
        out.push((cur.join("\n"), cur.len()));
    }
    out
}

/// What a memory write needs: the command and the child's environment.
pub struct Memory<'a> {
    /// `IL_ARCHIVE_MEMORY_CMD`, or `None` for `trusty-memory`.
    pub cmd: Option<String>,
    /// The child's whole environment.
    pub environ: &'a [(String, String)],
}

/// `write_note(body, palace, tags)`: the first stdout line, at most 120 characters.
///
/// # Errors
/// [`ArchiveError::Memory`] for a spawn failure, a timeout or a non-zero exit;
/// [`ArchiveError::Other`] for a command line `shlex` cannot split.
fn write_note(
    m: &Memory<'_>,
    body: &str,
    palace: &str,
    tags: &[String],
) -> Result<String, ArchiveError> {
    let cmd = m
        .cmd
        .as_deref()
        .filter(|c| !c.is_empty())
        .unwrap_or("trusty-memory");
    let mut argv = crate::secondary::shell::split(cmd)
        .map_err(|e| ArchiveError::Other(format!("ValueError: {e}")))?;
    argv.extend(["note".into(), body.into(), "--palace".into(), palace.into()]);
    for t in tags {
        argv.extend(["--tag".into(), t.clone()]);
    }
    let mut c = std::process::Command::new(&argv[0]);
    c.args(&argv[1..])
        .env_clear()
        .envs(m.environ.iter().cloned());
    let fail =
        |why: String| ArchiveError::Memory(format!("memory write failed for palace {palace}{why}"));
    let done = match crate::process::run_bounded(c, NOTE_TIMEOUT) {
        Ok(d) => d,
        Err(crate::process::RunFailure::Spawn(e) | crate::process::RunFailure::Wait(e)) => {
            return Err(fail(format!(
                ": {}",
                crate::writers::errno_text(&e, &argv[0])
            )));
        }
        Err(crate::process::RunFailure::Timeout) => {
            let list: Vec<String> = argv.iter().map(|a| py_repr(a)).collect();
            return Err(fail(format!(
                ": Command '[{}]' timed out after 120 seconds",
                list.join(", ")
            )));
        }
    };
    if !done.status.success() {
        let err = String::from_utf8_lossy(&done.stderr);
        return Err(fail(format!(
            " (exit {}): {}",
            exit_code(done.status),
            chars(strip(&err), 200)
        )));
    }
    let out = String::from_utf8_lossy(&done.stdout);
    Ok(splitlines(strip(&out))
        .first()
        .map(|l| chars(l, 120))
        .unwrap_or_default())
}

/// `CompletedProcess.returncode`: the code, or minus the signal.
fn exit_code(s: std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    s.code().or_else(|| s.signal().map(|n| -n)).unwrap_or(-1)
}

/// The palace map's inputs, shared by both targets.
pub struct Palaces<'a> {
    /// `--projects-dir` (made absolute only for reading).
    pub projects_dir: PathBuf,
    /// The Architect's session name (`ARCHITECT_SESSION`, default `tm-architect`).
    pub architect: &'a str,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palace_lines_match_the_script_pattern() {
        assert_eq!(palace_in("- trusty-memory palace: pal-a\n"), Some("pal-a"));
        assert_eq!(
            palace_in("  * Trusty-Memory Palace:Pal_B  \n"),
            Some("Pal_B")
        );
        assert_eq!(palace_in("trusty-memory palace: -x"), None);
        assert_eq!(palace_in("trusty-memory palace: a b"), None);
        assert_eq!(palace_in("x trusty-memory palace: a"), None);
        assert_eq!(project_of("tm-proj-01"), "proj");
        assert_eq!(project_of("tm-a-b"), "a-b");
        assert_eq!(project_of("x-"), "x-");
    }

    #[test]
    fn batch_lines_cuts_and_groups_like_the_script() {
        let long = "x".repeat(2100);
        let b = batch_lines(&[long, "y".into()], 2002);
        assert_eq!(b.len(), 2);
        assert_eq!(b[0].chars().count(), 2000);
        assert!(b[0].ends_with("..."));
        assert_eq!(batch_lines(&["a".into(), "b".into()], 10), vec!["a\nb"]);
    }

    #[test]
    fn an_unreadable_palace_file_is_an_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(dir.path().join("p.md")).expect("mkdir");
        assert!(palace_line("p", dir.path()).is_err());
        assert_eq!(palace_line("q", dir.path()), Ok(None));
    }
}
