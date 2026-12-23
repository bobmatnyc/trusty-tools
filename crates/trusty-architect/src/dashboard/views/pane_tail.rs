//! `dashboard_pane_tail.py`: `session_pane_tail`, the ephemeral provider of
//! a session's masked pane tail.
//!
//! Why: a Decision shows the session's most recent pane lines; the text may
//! hold secrets, so it is masked before it leaves and is never written.
//! What: [`PaneTailProvider::session_pane_tail`] finds the pane of the
//! session named exactly `name` through the poller's `list_panes` (the
//! active pane, else the first), captures it with soft wraps joined, masks
//! it with [`mask_pane_text`] (`hard_wraps`), drops trailing blank rows and
//! keeps the last `n`. A failure is a [`PaneTailFailure`], never an empty
//! tail. Successes are cached in the provider for `ttl` seconds. The poller
//! ([`PanePoller`]) and the clock are parameters.
//! Test: `pane_tail_matches_python_goldens` (tests/views_parity.rs).
// #12299: W4b slice 3.

use std::collections::HashMap;
use std::sync::Mutex;

use super::pane::{DEFAULT_LINES, MAX_LINES, MIN_LINES, is_blank};
use super::pane_tail_mask::mask_pane_text;
use serde_json::Value;

use super::{ViewsError, dict, dumps, text};
use crate::pyjson_load::PyValue;

/// Characters per line before the `…` cut.
pub const LINE_MAX: usize = 300;
/// Seconds a capture is served from memory.
pub const TTL: f64 = 3.0;

/// Why a poller call did not answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PollFail {
    /// The poller's `TmuxError`, with `str(e)`.
    Tmux(String),
    /// Any other exception: it escapes, as in the Python.
    Raised(ViewsError),
}

/// The poller surface the provider uses (`fleet-poll.py`).
pub trait PanePoller {
    /// `list_panes()`: one dict per pane (`session`, `pane`, `active`, ...).
    ///
    /// # Errors
    /// The poller's failure.
    fn list_panes(&self) -> Result<Vec<Value>, PollFail>;
    /// `capture_pane(pane, history=n, join=True)`: the pane text (any
    /// other value is a capture failure).
    ///
    /// # Errors
    /// The poller's failure.
    fn capture_pane(&self, pane: &Value, history: usize, join: bool) -> Result<Value, PollFail>;
}

/// A masked tail: `lines` oldest first; `truncated` when older lines exist.
#[derive(Debug, Clone, PartialEq)]
pub struct PaneTail {
    /// The session name.
    pub session: String,
    /// The kept lines.
    pub lines: Vec<String>,
    /// The clock reading the capture was taken at.
    pub captured_at: f64,
    /// More lines than `n` were there.
    pub truncated: bool,
}

/// No tail: `kind` is `not_running` or `capture_failed`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneTailFailure {
    /// The session name.
    pub session: String,
    /// `not_running` or `capture_failed`.
    pub kind: &'static str,
    /// Why, for the server's log.
    pub detail: String,
}

/// `session_pane_tail`'s answer.
#[derive(Debug, Clone, PartialEq)]
pub enum TailResult {
    /// A tail.
    Tail(PaneTail),
    /// No tail.
    Failure(PaneTailFailure),
}

impl TailResult {
    /// `dataclasses.asdict(result)` plus `type`, as JSON.
    pub fn to_json(&self) -> String {
        let v = match self {
            Self::Tail(t) => dict(vec![
                ("session", text(t.session.clone())),
                (
                    "lines",
                    PyValue::List(t.lines.iter().cloned().map(text).collect()),
                ),
                ("captured_at", PyValue::Float(t.captured_at)),
                ("truncated", PyValue::Bool(t.truncated)),
                ("type", text("PaneTail")),
            ]),
            Self::Failure(f) => dict(vec![
                ("session", text(f.session.clone())),
                ("kind", text(f.kind)),
                ("detail", text(f.detail.clone())),
                ("type", text("PaneTailFailure")),
            ]),
        };
        dumps(&v)
    }
}

/// `clamp_lines(n)`: `None` gives [`DEFAULT_LINES`], else clamped.
pub fn clamp_lines(n: Option<i64>) -> usize {
    n.map_or(DEFAULT_LINES, |n| {
        usize::try_from(n.clamp(MIN_LINES as i64, MAX_LINES as i64)).unwrap_or(DEFAULT_LINES)
    })
}

/// `_pick_pane(panes, name)`: the active pane of session `name`, else its
/// first.
///
/// # Errors
/// A pane that is not a dict (`AttributeError`).
fn pick_pane<'a>(panes: &'a [Value], name: &str) -> Result<Option<&'a Value>, ViewsError> {
    let get = |p: &'a Value, key: &str| match p {
        Value::Object(o) => Ok(o.get(key)),
        other => Err(ViewsError::new(
            "AttributeError",
            format!("'{}' object has no attribute 'get'", type_name(other)),
        )),
    };
    let mut mine = Vec::new();
    for p in panes {
        if get(p, "session")?.and_then(Value::as_str) == Some(name) {
            mine.push(p);
        }
    }
    for p in &mine {
        if get(p, "active")?.and_then(Value::as_str) == Some("11") {
            return Ok(Some(p));
        }
    }
    Ok(mine.first().copied())
}

/// `type(v).__name__` of a decoded JSON value.
fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// `_tail(raw, n)`: masked whole, trailing blank rows dropped, last `n`.
///
/// Why: the daemon's debounced Decision push (#11065 phase 5) carries the
/// same masked tail the provider serves, so it calls this one masker.
/// What: masks `raw` whole with [`mask_pane_text`] (lines cut at
/// [`LINE_MAX`]), drops trailing blank rows, keeps the last `n`; the bool
/// is true when older lines were dropped.
/// Test: `pane_tail_matches_python_goldens`; the push side is covered in
/// trusty-mpm's control actor tests.
pub fn masked_tail(raw: &str, n: usize) -> (Vec<String>, bool) {
    let max_lines = raw.matches('\n').count() + 1;
    let masked = mask_pane_text(raw, max_lines, LINE_MAX, true);
    let mut lines: Vec<&str> = if masked.is_empty() {
        Vec::new()
    } else {
        masked.split('\n').collect()
    };
    while lines.last().is_some_and(|l| is_blank(l)) {
        lines.pop();
    }
    let keep = lines.len().saturating_sub(n);
    (
        lines[keep..].iter().map(|s| (*s).to_owned()).collect(),
        lines.len() > n,
    )
}

/// The cache: `(name, n)` to `(expires at, tail)`.
type Cache = HashMap<(String, usize), (f64, PaneTail)>;

/// Captures, masks and caches pane tails; the cache is in this object only.
pub struct PaneTailProvider<P: PanePoller> {
    poller: P,
    ttl: f64,
    clock: Box<dyn Fn() -> f64 + Send + Sync>,
    cache: Mutex<Cache>,
}

impl<P: PanePoller> PaneTailProvider<P> {
    /// A provider over `poller` with `ttl` and `clock`.
    pub fn new(poller: P, ttl: f64, clock: Box<dyn Fn() -> f64 + Send + Sync>) -> Self {
        Self {
            poller,
            ttl,
            clock,
            cache: Mutex::new(HashMap::new()),
        }
    }

    /// The poller this provider asks.
    pub fn poller(&self) -> &P {
        &self.poller
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Cache> {
        self.cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Why: `session_pane_tail(name, n)`.
    /// What: `n` clamped ([`clamp_lines`]); expired cache entries dropped;
    /// a live entry answers; else a capture, cached only when it is a tail.
    /// Test: `pane_tail_matches_python_goldens` (`tail-cache`).
    ///
    /// # Errors
    /// What the Python lets escape: a non-dict pane, a poller exception
    /// that is not its `TmuxError`.
    pub fn session_pane_tail(&self, name: &str, n: Option<i64>) -> Result<TailResult, ViewsError> {
        let n = clamp_lines(n);
        let now = (self.clock)();
        let hit = {
            let mut c = self.lock();
            c.retain(|_, (exp, _)| *exp > now);
            c.get(&(name.to_owned(), n)).map(|(_, t)| t.clone())
        };
        if let Some(t) = hit {
            return Ok(TailResult::Tail(t));
        }
        let result = self.capture(name, n, now)?;
        if let TailResult::Tail(t) = &result {
            self.lock()
                .insert((name.to_owned(), n), (now + self.ttl, t.clone()));
        }
        Ok(result)
    }

    fn capture(&self, name: &str, n: usize, now: f64) -> Result<TailResult, ViewsError> {
        let fail = |kind: &'static str, detail: String| {
            Ok(TailResult::Failure(PaneTailFailure {
                session: name.to_owned(),
                kind,
                detail,
            }))
        };
        let panes = match self.poller.list_panes() {
            Ok(p) => p,
            Err(PollFail::Tmux(e)) => return fail("capture_failed", format!("list-panes: {e}")),
            Err(PollFail::Raised(e)) => return Err(e),
        };
        let Some(pane) = pick_pane(&panes, name)? else {
            let shown = crate::pystr::py_repr(name);
            return fail("not_running", format!("no tmux session named {shown}"));
        };
        let raw = match self.poller.capture_pane(pane, n, true) {
            Ok(Value::String(s)) => s,
            Ok(other) => {
                let kind = type_name(&other);
                return fail("capture_failed", format!("capture returned {kind}"));
            }
            Err(PollFail::Tmux(e)) => return fail("capture_failed", e),
            Err(PollFail::Raised(e)) => return Err(e),
        };
        let (lines, truncated) = masked_tail(&raw, n);
        Ok(TailResult::Tail(PaneTail {
            session: name.to_owned(),
            lines,
            captured_at: now,
            truncated,
        }))
    }
}
