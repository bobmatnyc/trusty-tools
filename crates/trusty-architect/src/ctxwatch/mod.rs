//! The port of `ctx-watch.py`: the clear signals S1-S5 per session (SPEC-IL-01 section 7, #12294).
//!
//! Why: continuous context management needs a deterministic, no-LLM decision
//! of which sessions are clear candidates; `ctx-cycle` (W3a-3) and the
//! poller reuse the same readers.
//! What: per session of `local/il-schedule.json` it reads the IL session
//! record (`<project>/.trusty-mpm/datg/[<session>/]state.json`), the live
//! registry entry and transcript of the session, and `ctx-cycle.jsonl`;
//! [`eval::evaluate`] returns the candidates and one calibration row each.
//! [`cli::run`] is the script's command line: it writes only
//! `inbox/ctx-watch-state.json` (debounce) and appends
//! `local/usage/ctx-proxy.jsonl`. It never sends keys.
//! The library API W3a-3 needs is re-exported here: [`iso`], [`parse_iso`],
//! [`state_path_for`], [`entry_dir`], [`datg_env`], [`read_il`],
//! [`registry_entry`], [`transcript_for`], [`last_turn`], [`ctx_of`],
//! [`load_schedule`], [`thresholds_for`].
//! Test: `tests/ctxwatch_parity.rs` (the frozen script's goldens).

pub mod cli;
pub mod eval;
mod il_state;
mod transcript;

use std::path::Path;

pub use eval::{Candidate, ProxyRow, cleared_since, evaluate, evaluate_session};
pub use il_state::{datg_env, entry_dir, il_task_complete, read_il, state_path_for};
pub use transcript::{
    Turn, ctx_of, last_turn, parse_ctx_use, proxy_stale, registry_entry, transcript_ctx_use,
    transcript_for, turn_at_or_before,
};

use crate::dashboard::pending::from_iso;
use crate::il::json::Json;
use crate::poller::ctx_bar::{ARCHITECT_SESSION, levels_for_bar};
use crate::poller::pyfmt::py_float_repr;
use crate::pyjson_file::{LoadError, load};

/// `DEFAULT_THRESHOLDS`, in the script's key order.
///
/// Why: the built-in values must be the bundled `ctx-watch.py`'s, so a fresh
/// install with no `thresholds` in its schedule acts as the bundled copy does.
/// What: an installation's own bar (`thresholds.bar_ctx`,
/// `thresholds.approach_ctx` in `local/il-schedule.json`) overrides these in
/// [`thresholds_for`]; 350k/315k was one installation's setting.
/// Test: `ctx_watch_defaults_are_the_bundled_250k_bar`,
/// `ctx_watch_schedule_thresholds_win_over_the_defaults`.
pub const DEFAULT_THRESHOLDS: [(&str, i64); 15] = [
    ("floor_ctx", 150_000),
    ("stale_pct", 70),
    // #12433: the bundled ctx-watch.py's bar and approach (Architect ruling).
    ("bar_ctx", 250_000),
    ("approach_ctx", 220_000),
    ("guard_ctx", 400_000),
    ("s2_refire_s", 900),
    ("s3_min_idle_s", 600),
    ("s3_max_idle_s", 3000),
    ("s4_idle_s", 3600),
    ("boundary_slack_s", 180),
    ("fixed_base", 83_000),
    ("il_max_age_s", 900),
    ("rate_per_hour", 1),
    ("rate_per_day", 6),
    ("s2_after_clear_s", 1800),
];

/// An error inside one session's evaluation, as Python names it.
///
/// `Caught` is what `evaluate` catches per session (`OSError`, `KeyError`,
/// `ValueError`): it prints `ctx-watch: <name>: <Class>: <text>` and goes on.
/// `Fatal` is an error the script does not catch (`TypeError`,
/// `AttributeError`, `ZeroDivisionError`): the run stops, exit 1.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CtxWatchError {
    /// Caught per session.
    #[error("{class}: {text}")]
    Caught {
        /// The exception class name.
        class: String,
        /// `str(e)`.
        text: String,
    },
    /// Stops the run.
    #[error("{class}: {text}")]
    Fatal {
        /// The exception class name.
        class: &'static str,
        /// `str(e)`, or a plain description where the port cannot reach the script's words.
        text: String,
    },
}

impl CtxWatchError {
    /// `KeyError(key)`.
    pub fn key(key: &str) -> Self {
        Self::Caught {
            class: "KeyError".into(),
            text: crate::pystr::py_repr(key),
        }
    }

    /// An `OSError` subclass for `e` raised on `path`.
    pub fn os(e: &std::io::Error, path: &Path) -> Self {
        let shown = path.to_string_lossy();
        Self::Caught {
            class: crate::writers::os_class(e).into(),
            text: crate::writers::errno_text(e, &shown),
        }
    }

    /// A `TypeError` the script would raise uncaught.
    pub fn type_error(text: impl Into<String>) -> Self {
        Self::Fatal {
            class: "TypeError",
            text: text.into(),
        }
    }
}

/// A warning sink: one stderr line per call (the port's warnings, #12294).
pub type Warn<'a> = &'a dyn Fn(&str);

/// `iso(t)`: `datetime.fromtimestamp(t, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")`.
///
/// # Errors
/// `ValueError` (caught) for a time outside years 1..9999 or not finite, as
/// `fromtimestamp` raises.
pub fn iso(t: f64) -> Result<String, CtxWatchError> {
    let bad = || CtxWatchError::Caught {
        class: "ValueError".into(),
        text: format!("timestamp {} is out of range", py_float_repr(t)),
    };
    if !t.is_finite() {
        return Err(bad());
    }
    // `_PyTime_ObjectToTimeval` with ROUND_HALF_EVEN: only the whole second is printed.
    let mut secs = t.trunc();
    let us = ((t - secs) * 1e6).round_ties_even();
    if us >= 1e6 {
        secs += 1.0;
    } else if us < 0.0 {
        secs -= 1.0;
    }
    let dt = chrono::DateTime::from_timestamp(secs as i64, 0).ok_or_else(bad)?;
    let year = chrono::Datelike::year(&dt);
    if !(1..=9999).contains(&year) {
        return Err(bad());
    }
    Ok(dt.format("%Y-%m-%dT%H:%M:%SZ").to_string())
}

/// `parse_iso(s)` for a string: ISO (minute or second resolution, `Z` or an
/// offset) to epoch seconds; a naive time is UTC; `None` where Python raises.
pub fn parse_iso(s: &str) -> Option<f64> {
    from_iso(&s.replace('Z', "+00:00")).map(|us| us as f64 / 1e6)
}

/// `parse_iso(v)` for a JSON value: Python formats it with `str()` first, so
/// `None`, a bool or a container never parses and an integer reads as text.
pub fn parse_iso_value(v: Option<&Json>) -> Option<f64> {
    match v? {
        Json::Str(s) => parse_iso(s),
        Json::Int(n) => parse_iso(&n.to_string()),
        Json::Float(f) => parse_iso(&py_float_repr(*f)),
        _ => None,
    }
}

/// Python `str(v)` for the scalars the script formats (`None` for a missing value).
pub(crate) fn py_str(v: Option<&Json>) -> String {
    match v {
        None | Some(Json::Null) => "None".into(),
        Some(Json::Str(s)) => s.clone(),
        Some(Json::Int(n)) => n.to_string(),
        Some(Json::Float(f)) => py_float_repr(*f),
        Some(Json::Bool(true)) => "True".into(),
        Some(Json::Bool(false)) => "False".into(),
        Some(other) => other.dump_spaced(),
    }
}

/// A JSON number as Python compares it (a bool is 0 or 1); `None` otherwise.
pub(crate) fn num(v: &Json) -> Option<f64> {
    match v {
        Json::Int(n) => Some(*n as f64),
        Json::Float(f) => Some(*f),
        Json::Bool(b) => Some(f64::from(u8::from(*b))),
        _ => None,
    }
}

/// Python's float `a // b` (`float_floor_div`).
///
/// # Errors
/// `ZeroDivisionError` (fatal) for `b == 0`.
pub(crate) fn floordiv(a: f64, b: f64) -> Result<f64, CtxWatchError> {
    if b == 0.0 {
        return Err(CtxWatchError::Fatal {
            class: "ZeroDivisionError",
            text: "float floor division by zero".into(),
        });
    }
    let m = a % b;
    let mut div = (a - m) / b;
    if m != 0.0 && ((b < 0.0) != (m < 0.0)) {
        div -= 1.0;
    }
    if div == 0.0 {
        return Ok((0.0_f64).copysign(a / b));
    }
    let mut f = div.floor();
    if div - f > 0.5 {
        f += 1.0;
    }
    Ok(f)
}

/// `load_json(path, default)`: the parsed file, or `None` where the script
/// falls back to its default. #12294: a file that exists but does not load
/// warns once (the script is silent); a missing file warns only when `warn_missing`.
// #12294: departure: fail closed on an unreadable debounce state (Architect 12:14Z):
// `ctx-watch-state.json` is read by `cli::load_state`, never through this fallback.
pub(crate) fn load_json(path: &Path, warn_missing: bool, warn: Warn<'_>) -> Option<Json> {
    match load(path) {
        Ok(v) => Some(v),
        // #12294: departure: the script falls back silently; the port warns.
        Err(LoadError::NotFound(_)) => {
            if warn_missing {
                warn(&format!(
                    "ctx-watch: warning: {} is missing; read as empty",
                    path.display()
                ));
            }
            None
        }
        Err(LoadError::Other(e)) => {
            warn(&format!(
                "ctx-watch: warning: {} does not load ({e}); read as empty",
                path.display()
            ));
            None
        }
    }
}

/// `load_schedule(path)`: the schedule document, `{}` when it does not load.
/// #12294: a missing or broken schedule warns once (the script watches nothing, silently).
pub fn load_schedule(path: &Path, warn: Warn<'_>) -> Json {
    load_json(path, true, warn).unwrap_or(Json::Obj(Vec::new()))
}

/// The merged thresholds of one session: defaults, then the schedule's
/// `thresholds`, then the entry's own, then the Architect bar levels.
#[derive(Debug, Clone, PartialEq)]
pub struct Thresholds(pub Json);

impl Thresholds {
    /// `th[key]` as a number.
    ///
    /// # Errors
    /// `KeyError` (caught) for a missing key; `TypeError` (fatal) for a
    /// value that is not a number, where the script's comparison raises.
    pub fn num(&self, key: &str) -> Result<f64, CtxWatchError> {
        let v = self.0.get(key).ok_or_else(|| CtxWatchError::key(key))?;
        num(v).ok_or_else(|| {
            CtxWatchError::type_error(format!("threshold {key} is not a number: {}", v.dump()))
        })
    }
}

/// `dict.update(other or {})` for the threshold layers.
fn update(t: &mut Json, layer: Option<&Json>) -> Result<(), CtxWatchError> {
    match layer {
        None => Ok(()),
        Some(v) if !v.truthy() => Ok(()),
        Some(Json::Obj(m)) => {
            for (k, v) in m {
                t.set(k, v.clone());
            }
            Ok(())
        }
        Some(other) => Err(CtxWatchError::type_error(format!(
            "thresholds is not an object: {}",
            other.dump()
        ))),
    }
}

/// `thresholds_for(sched, entry)`.
///
/// Why: one place merges the threshold layers for every watcher; the
/// Architect alone takes its bar from `thresholds.architect_bar_ctx` (D8f).
/// What: defaults, then `sched.thresholds`, then `entry.thresholds`; when
/// the entry is the Architect session and the merged `architect_bar_ctx` is
/// a positive integer, `bar_ctx`, `approach_ctx` and `guard_ctx` become its
/// levels ([`levels_for_bar`]). The Architect bar is a kept departure: the
/// bundled copy dropped it (#12433, see the README).
/// Test: `ctxwatch_goldens_replay_against_the_port` (`architect-bar` case),
/// `ctx_watch_schedule_thresholds_win_over_the_defaults`.
///
/// # Errors
/// `TypeError` (fatal) for a `thresholds` value that is not an object.
pub fn thresholds_for(sched: &Json, entry: &Json) -> Result<Thresholds, CtxWatchError> {
    let mut t = Json::Obj(
        DEFAULT_THRESHOLDS
            .iter()
            .map(|(k, v)| ((*k).to_owned(), Json::Int(*v)))
            .collect(),
    );
    update(&mut t, sched.get("thresholds"))?;
    update(&mut t, entry.get("thresholds"))?;
    let bar = match t.get("architect_bar_ctx") {
        Some(Json::Int(b)) => Some(*b),
        Some(Json::Bool(b)) => Some(i64::from(*b)),
        _ => None,
    };
    if entry.get("name").and_then(Json::as_str) == Some(ARCHITECT_SESSION)
        && let Some(b) = bar.filter(|b| *b > 0)
    {
        let (bar, approach, guard) = levels_for_bar(b);
        t.set("bar_ctx", bar);
        t.set("approach_ctx", approach);
        t.set("guard_ctx", guard);
    }
    Ok(Thresholds(t))
}

/// `json.dumps` text with `ensure_ascii=True`: every character past `~` as
/// `\uXXXX` (surrogate pairs above U+FFFF). The input is [`Json`] dump text,
/// whose only non-ASCII characters sit inside strings.
pub(crate) fn ascii(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c <= '~' {
            out.push(c);
            continue;
        }
        let mut units = [0u16; 2];
        for u in c.encode_utf16(&mut units) {
            out.push_str(&format!("\\u{u:04x}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_rounds_to_the_microsecond_then_prints_the_second() {
        assert_eq!(iso(0.0).as_deref(), Ok("1970-01-01T00:00:00Z"));
        assert_eq!(iso(59.9999996).as_deref(), Ok("1970-01-01T00:01:00Z"));
        assert_eq!(iso(-0.5).as_deref(), Ok("1969-12-31T23:59:59Z"));
        assert!(iso(f64::NAN).is_err());
        assert!(iso(1e18).is_err());
    }

    #[test]
    fn floordiv_matches_python() {
        assert_eq!(floordiv(7.0, 2.0), Ok(3.0));
        assert_eq!(floordiv(-7.0, 2.0), Ok(-4.0));
        assert_eq!(floordiv(1_760_680_800.0, 900.0), Ok(1_956_312.0));
        assert!(floordiv(1.0, 0.0).is_err());
    }

    #[test]
    fn ascii_escapes_like_ensure_ascii() {
        assert_eq!(
            ascii("\"a\u{e9}\u{1f4c5}\u{7f}\""),
            "\"a\\u00e9\\ud83d\\udcc5\\u007f\""
        );
    }
}
