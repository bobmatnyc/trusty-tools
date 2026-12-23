//! `effort-governor.py`: the weekly-usage reading, the per-session decision
//! and `inbox/effort-state.json` (#12289).
//!
//! Why: lower `/effort` on the account's PM sessions past 90% of the weekly
//! limit and restore it after the reset, without ever sending keys here.
//! What: [`reading`] takes the newest ledger row (the active account),
//! [`decide`] lists the sessions that need a change, [`commit`] records a
//! sent change, [`load_state`] / [`save_state`] read and write the state
//! file as the script does, [`live_sessions`] lists the `tm-*` sessions.
//! A shape the script crashes on is an `Err` with the exception's text.
//! #12433: [`skip_sessions`] follows the bundled copy (#10571 S1) through
//! `poller::skip`, the poller's own set: the Architect and its poller by
//! `ARCHITECT_SESSION` / `ARCHITECT_POLL_SESSION`, plus `tm-supervisor-collector`.
//! Test: `tests/session_parity.rs` (`governor_goldens_replay`).

use std::io::ErrorKind;
use std::path::Path;

use super::SessionTmux;
use crate::poller::steps::usage::{Reading as Row, UtcTime, effective};
use crate::profiles::odict::{dict, get, remove, set, setdefault, text};
use crate::pyjson_load::{PyValue, loads};
use crate::pystr::is_space;
use crate::pyval::{dumps, py_str, truthy, type_name};
use crate::writers::errno_text;

/// `SKIP`: the sessions the governor never lists or changes.
///
/// Why: #12433 (bundled #10571 S1): a renamed Architect (`tm fleet init
/// --session`) must stay ungoverned, and no instance's names are built in.
/// What: [`crate::poller::skip::skip_sessions`], the one set the poller uses too.
/// Test: `governor_goldens_replay` (the `gov_skip_named_*` and `gov_live_named_architect` cases).
pub(crate) fn skip_sessions(env: &dyn Fn(&str) -> Option<String>) -> [String; 3] {
    crate::poller::skip::skip_sessions(env)
}

/// `MEDIUM_AT`, `LOW_AT`.
pub(crate) const MEDIUM_AT: f64 = 90.0;
const LOW_AT: f64 = 95.0;
/// `LEVELS`: the levels `--commit` and `effort-send` accept.
pub(crate) const LEVELS: [&str; 3] = ["medium", "low", "auto"];

/// The freshest reading for the active account (`reading()`'s dict).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Rd {
    pub(crate) account: String,
    /// `e["pctwk"] or 0`, as a number and as Python prints it.
    pub(crate) pct: f64,
    pub(crate) pct_text: String,
    pub(crate) stale: bool,
    /// The weekly reset, ISO, or `""`.
    pub(crate) reset: String,
}

/// One change `decide` lists: `<session> <level> <reason>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Change {
    pub(crate) session: String,
    pub(crate) level: &'static str,
    pub(crate) reason: String,
    /// #11826: `_chg`'s `reset`: the reading's for a lower, the state's
    /// `str(cur.get("reset", ""))` for a restore.
    pub(crate) reset: String,
}

impl Change {
    /// `_chg`'s `fingerprint`: `<session>|<level>|<reset>`.
    pub(crate) fn fingerprint(&self) -> String {
        format!("{}|{}|{}", self.session, self.level, self.reset)
    }
}

/// `level_for(pct)`: `None` (normal), `medium` or `low`.
pub(crate) fn level_for(pct: f64) -> Option<&'static str> {
    if pct < MEDIUM_AT {
        return None;
    }
    Some(if pct < LOW_AT { "medium" } else { "low" })
}

/// `reading(rows, now)`: `None` for an empty ledger.
///
/// # Errors
/// A row whose time, percent or reset has the wrong form (the script raises).
pub(crate) fn reading(rows: &[Row], now: UtcTime) -> Result<Option<Rd>, String> {
    let Some(rec) = rows.last() else {
        return Ok(None);
    };
    let e = effective(rec, now).map_err(|e| e.to_string())?;
    let pw = e.pctwk.filter(|p| p.get() != 0.0);
    Ok(Some(Rd {
        account: rec.account.clone(),
        pct: pw.map_or(0.0, |p| p.get()),
        pct_text: pw.map_or_else(|| "0".to_owned(), |p| p.py_str()),
        stale: e.stale,
        reset: e.resetwk.map(UtcTime::iso).unwrap_or_default(),
    }))
}

/// `d.get(k)` where `d` must be a dict, as the script calls it.
fn dict_get<'a>(d: &'a PyValue, k: &str) -> Result<Option<&'a PyValue>, String> {
    match d {
        PyValue::Dict(_) => Ok(get(d, k)),
        other => Err(format!(
            "AttributeError: '{}' object has no attribute 'get'",
            type_name(other)
        )),
    }
}

/// `decide(sessions, rd, state)`.
///
/// # Errors
/// A `sessions` table or entry of a shape the script crashes on.
pub(crate) fn decide(
    sessions: &[String],
    rd: Option<&Rd>,
    state: &PyValue,
    skip: &[String],
) -> Result<Vec<Change>, String> {
    let Some(rd) = rd.filter(|r| !r.stale) else {
        return Ok(Vec::new());
    };
    let want = level_for(rd.pct);
    let empty = dict(Vec::new());
    let mine = get(state, "sessions").unwrap_or(&empty);
    let mut sorted: Vec<&String> = sessions.iter().collect();
    sorted.sort();
    let mut out = Vec::new();
    for s in sorted {
        if skip.contains(s) {
            continue;
        }
        let cur = dict_get(mine, s)?.filter(|c| truthy(c));
        match (want, cur) {
            (None, Some(cur)) => {
                let same =
                    matches!(dict_get(cur, "account")?, Some(PyValue::Str(a)) if *a == rd.account);
                let why = if same {
                    "window reset"
                } else {
                    "account changed"
                };
                let reason = format!("{why}, reading {}% under {MEDIUM_AT}%", rd.pct_text);
                let reset = dict_get(cur, "reset")?.map(py_str).unwrap_or_default();
                out.push(change(s, "auto", reason, reset));
            }
            (None, None) => {}
            (Some(want), cur) => {
                let level = match cur {
                    None => None,
                    Some(PyValue::Dict(_)) => Some(
                        cur.and_then(|c| get(c, "level"))
                            .ok_or("KeyError: 'level'")?,
                    ),
                    Some(other) => {
                        return Err(format!(
                            "TypeError: '{}' object is not subscriptable",
                            type_name(other)
                        ));
                    }
                };
                if !matches!(level, Some(PyValue::Str(l)) if l == want) {
                    let reason = format!("{} at {}%", rd.account, rd.pct_text);
                    out.push(change(s, want, reason, rd.reset.clone()));
                }
            }
        }
    }
    Ok(out)
}

fn change(s: &str, level: &'static str, reason: String, reset: String) -> Change {
    Change {
        session: s.to_owned(),
        level,
        reason,
        reset,
    }
}

/// `load_state(path)`: the state dict, and a warning when the file exists but
/// is not a JSON object.
// #12289: the script reads a corrupt file as `{}` silently; the port keeps
// the `{}` and says so once on stderr.
pub(crate) fn load_state(path: &Path) -> (PyValue, Option<String>) {
    let shown = path.to_string_lossy();
    let warn = |why: String| {
        let line = format!("warning: {shown}: {why}; read as an empty state");
        (dict(Vec::new()), Some(line))
    };
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        // A path that cannot exist (missing, or under a file) is no state.
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return (dict(Vec::new()), None);
        }
        Err(e) => return warn(errno_text(&e, &shown)),
    };
    let Ok(body) = String::from_utf8(bytes) else {
        return warn("not UTF-8".to_owned());
    };
    match loads(&body) {
        Ok(v @ PyValue::Dict(_)) => (v, None),
        Ok(other) => warn(format!("a JSON {}, not an object", type_name(&other))),
        Err(e) => warn(e.msg),
    }
}

/// `commit(state, session, level, rd, now)`: records a sent change; `auto`
/// forgets the session.
///
/// # Errors
/// A `sessions` value that is not a dict (the script raises).
pub(crate) fn commit(
    state: &mut PyValue,
    session: &str,
    level: &str,
    rd: Option<&Rd>,
    now: UtcTime,
) -> Result<(), String> {
    let sess = setdefault(state, "sessions", dict(Vec::new())).ok_or("state is not a dict")?;
    if !matches!(sess, PyValue::Dict(_)) {
        let t = type_name(sess);
        return Err(format!(
            "TypeError: '{t}' object does not support item assignment"
        ));
    }
    if level == "auto" {
        remove(sess, session);
        return Ok(());
    }
    let field = |f: fn(&Rd) -> &str| text(rd.map_or("", f));
    let entry = dict(vec![
        ("level", text(level)),
        ("at", text(&now.iso())),
        ("account", field(|r| &r.account)),
        ("reset", field(|r| &r.reset)),
    ]);
    set(sess, session, entry);
    Ok(())
}

/// `save_state(state, path)`: `makedirs` of the parent, then
/// `json.dump(indent=1)` to `<path>.tmp` and `os.replace`.
///
/// # Errors
/// The `OSError` text the script would raise.
pub(crate) fn save_state(state: &PyValue, path: &Path) -> Result<(), String> {
    let os = |e: std::io::Error, p: &Path| errno_text(&e, &p.to_string_lossy());
    let parent = path.parent().unwrap_or(Path::new(""));
    if parent.as_os_str().is_empty() {
        // `os.makedirs("")` raises; Rust's create_dir_all would not.
        return Err("[Errno 2] No such file or directory: ''".to_owned());
    }
    std::fs::create_dir_all(parent).map_err(|e| os(e, parent))?;
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = std::path::PathBuf::from(tmp);
    std::fs::write(&tmp, dumps(state, Some(1), true)).map_err(|e| os(e, &tmp))?;
    std::fs::rename(&tmp, path).map_err(|e| os(e, path))
}

/// `live_sessions()`: the `tm-*` sessions, none skipped; and a warning when
/// tmux failed.
// #12289: the script answers `[]` silently on any tmux failure; the port
// keeps the `[]` and says so once on stderr.
pub(crate) fn live_sessions(
    tmux: &dyn SessionTmux,
    skip: &[String],
) -> (Vec<String>, Option<String>) {
    let failed = |why: String| {
        let line = format!("warning: tmux list-sessions {why}; no live sessions");
        (Vec::new(), Some(line))
    };
    match tmux.read(&["list-sessions", "-F", "#{session_name}"]) {
        Ok((0, out)) => {
            let out = String::from_utf8_lossy(&out);
            let names = out
                .split(is_space)
                .filter(|s| s.starts_with("tm-") && !skip.iter().any(|k| k == s))
                .map(str::to_owned)
                .collect();
            (names, None)
        }
        Ok((code, _)) => failed(format!("exited {code}")),
        Err(e) => failed(format!("failed ({e})")),
    }
}
