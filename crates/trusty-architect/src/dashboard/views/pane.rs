//! `dashboard_pane.py`: `GET /api/pane`, the last lines of one tmux
//! session's pane, read-only and masked.
//!
//! Why: the dashboard's "Show session" control reads what a session is doing
//! without attaching; the server sends the JSON of `capture`'s answer.
//! What: [`capture`] validates the name (`tm-<name>`, present in `tmux
//! list-sessions`), runs `tmux capture-pane` with an exact `=<session>:`
//! target through the injected runner, masks each line
//! ([`super::pane_mask::mask`]) and keeps a 3 s per-`(session, lines)`
//! cache ([`PaneCache`]). The runner and the clock are parameters; nothing
//! here starts tmux by itself except [`system_tmux`], the real runner.
//! Test: `pane_matches_python_goldens` (tests/views_parity.rs).
// #12299: W4b slice 3.

use std::collections::{BTreeSet, HashMap};
use std::sync::Mutex;

use super::pane_mask::mask;
use super::{ViewsError, dict, dumps, text};
use crate::pyjson_load::PyValue;
use crate::pystr::{digit_value, is_space, rstrip, splitlines, strip};
use crate::questions::ExactTarget;

/// Lines when the query gives none or no integer.
pub const DEFAULT_LINES: usize = 40;
/// The smallest line count served.
pub const MIN_LINES: usize = 10;
/// The largest line count served.
pub const MAX_LINES: usize = 200;
/// Seconds a capture is served from the cache.
pub const CACHE_TTL: f64 = 3.0;
/// Python's `int()` refuses a string of more digits than this.
const INT_MAX_STR_DIGITS: usize = 4300;

/// One tmux run, as `subprocess.run(..., capture_output=True, text=True,
/// timeout=3)` ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TmuxRun {
    /// It ran: the exit code and the raw output.
    Ran {
        /// Exit code.
        code: i32,
        /// Stdout bytes.
        stdout: Vec<u8>,
        /// Stderr bytes.
        stderr: Vec<u8>,
    },
    /// It could not start or passed the bound (`OSError`, `SubprocessError`).
    Failed,
}

/// The real runner: `tmux <args>` with a 3 s bound.
pub fn system_tmux(args: &[&str]) -> TmuxRun {
    let mut cmd = std::process::Command::new("tmux");
    cmd.args(args);
    match crate::process::run_bounded(cmd, std::time::Duration::from_secs(3)) {
        Ok(f) => TmuxRun::Ran {
            code: f.status.code().unwrap_or(-1),
            stdout: f.stdout,
            stderr: f.stderr,
        },
        Err(_) => TmuxRun::Failed,
    }
}

/// The `"ok"` payload: `{session, lines, captured_at, truncated}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanePayload {
    /// The session name.
    pub session: String,
    /// The masked lines, oldest first.
    pub lines: Vec<String>,
    /// The capture time, `%Y-%m-%dT%H:%M:%SZ`.
    pub captured_at: String,
    /// Older lines exist beyond the ones kept.
    pub truncated: bool,
}

impl PanePayload {
    fn to_py(&self) -> PyValue {
        dict(vec![
            ("session", text(self.session.clone())),
            (
                "lines",
                PyValue::List(self.lines.iter().cloned().map(text).collect()),
            ),
            ("captured_at", text(self.captured_at.clone())),
            ("truncated", PyValue::Bool(self.truncated)),
        ])
    }
}

/// `capture`'s answer: `(status, payload)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Capture {
    /// `"ok"`: the payload.
    Ok(PanePayload),
    /// `"not_found"`: a bad name, or no running session of that name.
    NotFound,
    /// `"unavailable"`: tmux cannot be asked, or the capture failed.
    Unavailable(&'static str),
}

impl Capture {
    /// `json.dumps((status, payload))`.
    pub fn to_json(&self) -> String {
        let (st, payload) = match self {
            Self::Ok(p) => ("ok", p.to_py()),
            Self::NotFound => ("not_found", PyValue::Null),
            Self::Unavailable(m) => ("unavailable", text(*m)),
        };
        dumps(&PyValue::List(vec![text(st), payload]))
    }
}

/// The in-memory cache: `(session, lines)` to `(captured at, payload)`.
#[derive(Debug, Default)]
pub struct PaneCache(Mutex<HashMap<(String, usize), (f64, PanePayload)>>);

/// `valid_name(name)`: `^tm-[A-Za-z0-9._-]{1,64}$`, whole string.
pub fn valid_name(name: &str) -> bool {
    name.strip_prefix("tm-").is_some_and(|rest| {
        let n = rest.chars().count();
        (1..=64).contains(&n)
            && rest
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    })
}

/// Python `int(s)` for a `str`, as far as the clamp needs it: `None` for a
/// `ValueError`, else the value saturated to `i64`.
fn py_int(s: &str) -> Option<i64> {
    let s = strip(s);
    let (neg, body) = match s.strip_prefix('-') {
        Some(b) => (true, b),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    if body.is_empty() || body.starts_with('_') || body.ends_with('_') || body.contains("__") {
        return None;
    }
    let digits: Vec<u32> = body
        .chars()
        .filter(|c| *c != '_')
        .map(digit_value)
        .collect::<Option<_>>()?;
    if digits.len() > INT_MAX_STR_DIGITS {
        return None;
    }
    let n = digits.iter().fold(0i64, |a, d| {
        a.saturating_mul(10).saturating_add(i64::from(*d))
    });
    Some(if neg { -n } else { n })
}

/// Why: `clamp_lines(value)`: the line count from the query value.
/// What: `DEFAULT_LINES` when missing or not an integer, else clamped to
/// `MIN_LINES..=MAX_LINES`.
/// Test: `pane_matches_python_goldens` (`capture-lines-values`).
pub fn clamp_lines(value: Option<&str>) -> usize {
    match value.and_then(py_int) {
        None => DEFAULT_LINES,
        Some(n) => {
            usize::try_from(n.clamp(MIN_LINES as i64, MAX_LINES as i64)).unwrap_or(DEFAULT_LINES)
        }
    }
}

/// Text-mode decoding of tmux output: strict UTF-8 (Python's
/// `UnicodeDecodeError` escapes), then universal newlines.
fn decode(bytes: &[u8]) -> Result<String, ViewsError> {
    let s = std::str::from_utf8(bytes).map_err(|e| {
        ViewsError::new(
            "UnicodeDecodeError",
            crate::pyjson_file::decode_error(bytes, &e),
        )
    })?;
    Ok(crate::writers::universal_newlines(s.to_owned()))
}

/// `dashboard_harness.tmux_sessions(run)`: the live session names, or
/// `None` when tmux cannot be asked (no server counts as an empty set).
///
/// # Errors
/// Output that is not UTF-8.
fn tmux_sessions(run: &dyn Fn(&[&str]) -> TmuxRun) -> Result<Option<BTreeSet<String>>, ViewsError> {
    let TmuxRun::Ran {
        code,
        stdout,
        stderr,
    } = run(&["list-sessions", "-F", "#{session_name}"])
    else {
        return Ok(None);
    };
    let out = decode(&stdout)?;
    let err = decode(&stderr)?;
    if code != 0 {
        return Ok(err.contains("no server running").then(BTreeSet::new));
    }
    Ok(Some(
        splitlines(&out)
            .into_iter()
            .map(strip)
            .filter(|x| !x.is_empty())
            .map(str::to_owned)
            .collect(),
    ))
}

/// `_tail(raw, n)`: the last `n` right-trimmed lines (trailing blank lines
/// dropped) and whether more were there.
fn tail(raw: &str, n: usize) -> (Vec<String>, bool) {
    let mut lines: Vec<&str> = raw.split('\n').map(rstrip).collect();
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    let truncated = lines.len() > n;
    let keep = lines.len().saturating_sub(n);
    (
        lines[keep..].iter().map(|s| (*s).to_owned()).collect(),
        truncated,
    )
}

/// `datetime.fromtimestamp(t, utc)` (microseconds rounded half to even),
/// then `%Y-%m-%dT%H:%M:%SZ`.
pub(crate) fn utc_seconds(t: f64) -> Result<String, ViewsError> {
    let whole = t.floor();
    let us = ((t - whole) * 1e6).round_ties_even();
    let secs = whole as i64 + i64::from(us >= 1e6);
    chrono::DateTime::from_timestamp(secs, 0)
        .filter(|_| t.is_finite())
        .map(|d| d.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .ok_or_else(|| {
            ViewsError::new(
                "OverflowError",
                "timestamp out of range for platform time_t",
            )
        })
}

/// Why: `capture(session, lines, run, now, use_cache)`, the `/api/pane`
/// view.
/// What: a bad name is `NotFound` before tmux is asked; then
/// `tmux_sessions` (`None` is `Unavailable("tmux cannot be asked")`, an
/// absent name `NotFound`); `now` is read once; a cache entry younger than
/// [`CACHE_TTL`] answers when `use_cache`; else `capture-pane -p -J -t
/// =<session>: -S -<n>` runs, a failure or non-zero exit is
/// `Unavailable("capture failed")`, and the masked tail is cached (expired
/// entries dropped) and returned.
/// Test: `pane_matches_python_goldens`, `capture_passes_exact_session_target_to_capture_pane`.
///
/// # Errors
/// tmux output that is not UTF-8 (`UnicodeDecodeError`), or a clock
/// outside the calendar.
pub fn capture(
    session: &str,
    lines: Option<&str>,
    run: &dyn Fn(&[&str]) -> TmuxRun,
    now: &dyn Fn() -> f64,
    cache: &PaneCache,
    use_cache: bool,
) -> Result<Capture, ViewsError> {
    if !valid_name(session) {
        return Ok(Capture::NotFound);
    }
    let n = clamp_lines(lines);
    let Some(live) = tmux_sessions(run)? else {
        return Ok(Capture::Unavailable("tmux cannot be asked"));
    };
    if !live.contains(session) {
        return Ok(Capture::NotFound);
    }
    let t = now();
    let key = (session.to_owned(), n);
    if use_cache
        && let Some((at, payload)) = lock(cache).get(&key)
        && t - at < CACHE_TTL
    {
        return Ok(Capture::Ok(payload.clone()));
    }
    // #12299: exact `=<session>:` via the crate's own helper (#8443; leaf crate).
    let target = ExactTarget::active_window(session);
    let start = format!("-{n}");
    let TmuxRun::Ran {
        code,
        stdout,
        stderr,
    } = run(&[
        "capture-pane",
        "-p",
        "-J",
        "-t",
        target.as_target(),
        "-S",
        &start,
    ])
    else {
        return Ok(Capture::Unavailable("capture failed"));
    };
    let raw = decode(&stdout)?;
    decode(&stderr)?;
    if code != 0 {
        return Ok(Capture::Unavailable("capture failed"));
    }
    let (kept, truncated) = tail(&raw, n);
    let payload = PanePayload {
        session: session.to_owned(),
        lines: kept.iter().map(|l| mask(l)).collect(),
        captured_at: utc_seconds(t)?,
        truncated,
    };
    let mut c = lock(cache);
    c.retain(|_, (at, _)| t - *at < CACHE_TTL);
    c.insert(key, (t, payload.clone()));
    Ok(Capture::Ok(payload))
}

/// The cache map; a poisoned lock still holds a usable map.
fn lock(
    cache: &PaneCache,
) -> std::sync::MutexGuard<'_, HashMap<(String, usize), (f64, PanePayload)>> {
    cache
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// `str.isspace()` for every character: a blank line.
pub(crate) fn is_blank(s: &str) -> bool {
    s.chars().all(is_space)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_line_counts_follow_python() {
        assert!(valid_name("tm-a.b_c-1") && !valid_name("tm-") && !valid_name("tm-a\n"));
        assert_eq!(clamp_lines(Some(" +1_5 ")), 15);
        assert_eq!(clamp_lines(Some(&"9".repeat(4301))), DEFAULT_LINES);
        assert_eq!(clamp_lines(Some(&"9".repeat(40))), MAX_LINES);
    }

    // #12299: the argv the injected runner sees carries the exact target.
    #[test]
    fn capture_passes_exact_session_target_to_capture_pane() {
        let calls = std::cell::RefCell::new(Vec::<Vec<String>>::new());
        let run = |args: &[&str]| {
            calls
                .borrow_mut()
                .push(args.iter().map(|a| (*a).to_owned()).collect());
            let stdout = if args.first() == Some(&"list-sessions") {
                b"tm-alpha\ntm-alpha-two\n".to_vec()
            } else {
                b"one\ntwo\n".to_vec()
            };
            TmuxRun::Ran {
                code: 0,
                stdout,
                stderr: Vec::new(),
            }
        };
        let got = capture(
            "tm-alpha",
            Some("25"),
            &run,
            &|| 1_764_700_000.0,
            &PaneCache::default(),
            false,
        );
        assert!(matches!(got, Ok(Capture::Ok(_))), "{got:?}");
        let calls = calls.borrow();
        assert_eq!(
            calls.last().map(Vec::as_slice),
            Some(
                ["capture-pane", "-p", "-J", "-t", "=tm-alpha:", "-S", "-25"]
                    .map(String::from)
                    .as_slice()
            )
        );
    }

    #[test]
    fn captured_at_rounds_to_the_microsecond_first() {
        assert_eq!(
            utc_seconds(1_764_700_000.999_999_6).ok().as_deref(),
            Some("2025-12-02T18:26:41Z")
        );
        assert_eq!(
            utc_seconds(1_764_700_000.25).ok().as_deref(),
            Some("2025-12-02T18:26:40Z")
        );
    }
}
