//! The port of the Architect's `datg-hook.sh` wrapper (#12298).
//!
//! Why: the wrapper runs on every SessionStart, PreToolUse(Agent|Task) and
//! Stop turn of a DATG PM; the stable-script port moves it to Rust while the
//! verb it calls (`datg.py hook`) stays Python (Architect ruling F5). The
//! port is unwired: no binary, hook config or rule reaches it.
//! What: [`run`] does what the script does, in order. A session name (arg 1,
//! else `DATG_SESSION`) gates the run on the tmux session of `TMUX_PANE`
//! and is exported as `DATG_SESSION`; a project (arg 2, else `DATG_PROJECT`)
//! is exported as `CLAUDE_PROJECT_DIR`; `python3 <checkout>/scripts/datg.py
//! hook` runs with the hook's stdin and its stderr dropped; its stdout, less
//! trailing newlines, passes through the cap stage ([`cap_stage`]). Every
//! path exits 0 (fail open).
//!
//! Shell behaviour kept as it is, oddities included:
//! - an empty arg or variable counts as unset (`${1:-$X}`), so an empty
//!   arg 1 falls back to `DATG_SESSION`, and an empty `DATG_SESSION` with no
//!   arg turns the gate off and still reaches the verb as empty;
//! - the tmux text loses its trailing newlines (and NUL bytes) before the
//!   exact compare, so `"name\n\n"` matches and `"name "` does not;
//! - the verb's exit code is ignored: a failing verb's output still prints;
//! - output that is not SessionStart JSON is printed less its trailing
//!   newlines, `\r` kept (`pretooluse-crlf`);
//! - a SessionStart document over the cap is re-serialized whole by
//!   `json.dumps` (spaced, ASCII-escaped, a newline added), other keys too;
//! - `DATG_HOOK_CAP` is read by Python `int()`: `" +1_00\n"` is 100, a
//!   negative cap cuts `t[:cap]` from the end, `0` keeps only the suffix,
//!   and a bad value passes the output through uncut with no spill;
//! - an `additionalContext` list or object longer than the cap truncates
//!   the spill file to empty (`open(full, "w")` runs before `write` raises)
//!   and passes the output through;
//! - a spill that cannot be opened passes the output through uncut.
//!
//! Known gaps, inherited from [`crate::pyjson_load`]: a lone surrogate
//! escape is read as U+FFFD (Python would fail the spill write and pass the
//! output through), and nesting past its `MAX_DEPTH` passes through where
//! Python would cap. Output that is not UTF-8 is printed as it is, which is
//! what Python's strict stdin decode under a UTF-8 locale leads to.
//! Test: `datg_wrap_golden_replays_against_the_port`
//! (tests/datg_wrap_parity.rs), `datg_wrap_is_unreachable_from_live_entry_points`
//! (tests/datg_wrap_unwired.rs).

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::poller::pyfmt::py_int_text;
use crate::pyjson_load::{PyValue, loads};
use crate::pyval::{dumps, get, is_str};

/// `${DATG_HOOK_CAP:-3500}`.
pub const DEFAULT_CAP: &str = "3500";
/// Where the cap stage writes the uncut context, under the checkout.
pub const SPILL: &str = ".trusty-mpm/datg-session-start.txt";
/// What the cap stage appends to the cut context.
const CUT: &str = " ...[cut; full text in .trusty-mpm/datg-session-start.txt; digest: python3 scripts/datg.py --project local/il digest]";
/// The tmux the script runs when `command -v tmux` finds none.
pub const TMUX_FALLBACK: &str = "/opt/homebrew/bin/tmux";

/// What [`run`] reads.
pub struct Context<'a> {
    /// The script's positional arguments (`$1` session name, `$2` project).
    pub args: &'a [String],
    /// The environment the script runs under; children get exactly this
    /// plus the exports, so the caller passes `std::env::vars()` live.
    pub env: &'a [(String, String)],
    /// The Architect checkout (the script's `$R`).
    pub checkout: &'a Path,
    /// The hook JSON on stdin, handed to the verb.
    pub stdin: &'a [u8],
}

/// A failure the wrapper swallowed; the script discards it, the port names it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WrapError {
    /// tmux or python3 could not be started.
    #[error("{program}: cannot run: {msg}")]
    Spawn {
        /// The program.
        program: PathBuf,
        /// The I/O error text.
        msg: String,
    },
    /// No `python3` on `PATH` (the shell's `OUT` is empty).
    #[error("no python3 on PATH")]
    NoPython,
    /// The spill file could not be opened or written.
    #[error("{path}: cannot write: {msg}")]
    Spill {
        /// The file.
        path: PathBuf,
        /// The I/O error text.
        msg: String,
    },
}

/// What a wrapper run prints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wrapped {
    /// Stdout bytes, exactly.
    pub stdout: Vec<u8>,
    /// Always 0: the script fails open.
    pub exit: i32,
    /// The failure swallowed on the way, if any.
    pub error: Option<WrapError>,
}

impl Wrapped {
    fn nothing(error: Option<WrapError>) -> Self {
        Self {
            stdout: Vec::new(),
            exit: 0,
            error,
        }
    }
}

/// `$NAME`, the last binding in `env`.
fn var<'a>(env: &'a [(String, String)], name: &str) -> Option<&'a str> {
    env.iter()
        .rev()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

/// `${N:-$NAME}`: a non-empty arg, else a non-empty variable.
fn arg_or_var<'a>(cx: &'a Context, n: usize, name: &str) -> Option<&'a str> {
    cx.args
        .get(n)
        .map(String::as_str)
        .filter(|a| !a.is_empty())
        .or_else(|| var(cx.env, name).filter(|v| !v.is_empty()))
}

/// `$(...)`: NUL bytes dropped, trailing newlines stripped.
fn substitution(out: &[u8]) -> Vec<u8> {
    let mut v: Vec<u8> = out.iter().copied().filter(|b| *b != 0).collect();
    while v.last() == Some(&b'\n') {
        v.pop();
    }
    v
}

/// Why: the shell finds `tmux` and `python3` on its own `PATH`; the port
/// must search the `PATH` it was given, not the parent's.
/// What: the first executable file named `name` in a `PATH` value, an empty
/// entry meaning the current directory, as `command -v` reads it.
/// Test: every golden case (stub `tmux` first on `PATH`).
pub fn which(name: &str, path: Option<&str>) -> Option<PathBuf> {
    path?.split(':').find_map(|dir| {
        let p = Path::new(if dir.is_empty() { "." } else { dir }).join(name);
        is_executable(&p).then_some(p)
    })
}

#[cfg(unix)]
fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(p: &Path) -> bool {
    p.is_file()
}

/// `$("$TMUX_BIN" display-message -p -t "$TMUX_PANE" '#{session_name}' 2>/dev/null)`:
/// `None` when tmux exits non-zero.
fn pane_session(cx: &Context, tmux: &Path, pane: &str) -> Result<Option<Vec<u8>>, WrapError> {
    let out = Command::new(tmux)
        .args(["display-message", "-p", "-t", pane, "#{session_name}"])
        .env_clear()
        .envs(cx.env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|e| WrapError::Spawn {
            program: tmux.to_path_buf(),
            msg: e.to_string(),
        })?;
    Ok(out.status.success().then(|| substitution(&out.stdout)))
}

/// `$(python3 "$R/scripts/datg.py" hook 2>/dev/null)`, stdin forwarded.
fn run_verb(cx: &Context, exports: &[(&str, &str)]) -> Result<Vec<u8>, WrapError> {
    let py = which("python3", var(cx.env, "PATH")).ok_or(WrapError::NoPython)?;
    let spawn_err = |e: std::io::Error| WrapError::Spawn {
        program: py.clone(),
        msg: e.to_string(),
    };
    let mut child = Command::new(&py)
        .arg(cx.checkout.join("scripts").join("datg.py"))
        .arg("hook")
        .env_clear()
        .envs(cx.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .envs(exports.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(spawn_err)?;
    // A thread feeds stdin so a verb that prints before it reads cannot deadlock.
    let input = cx.stdin.to_vec();
    let feeder = child.stdin.take().map(|mut s| {
        std::thread::spawn(move || {
            // A verb that exits without reading closes the pipe; the shell ignores that too.
            let _ = s.write_all(&input);
        })
    });
    let out = child.wait_with_output().map_err(spawn_err)?;
    if let Some(f) = feeder {
        // The feeder only writes; a panic there leaves nothing to recover.
        let _ = f.join();
    }
    Ok(substitution(&out.stdout))
}

/// Why: the wrapper's whole contract is stdout and exit 0, plus the spill
/// file and the environment the verb sees.
/// What: see the module doc.
/// Test: `datg_wrap_golden_replays_against_the_port`.
pub fn run(cx: &Context) -> Wrapped {
    let mut exports: Vec<(&str, &str)> = Vec::new();
    if let Some(want) = arg_or_var(cx, 0, "DATG_SESSION") {
        let Some(pane) = var(cx.env, "TMUX_PANE").filter(|p| !p.is_empty()) else {
            return Wrapped::nothing(None);
        };
        let tmux =
            which("tmux", var(cx.env, "PATH")).unwrap_or_else(|| PathBuf::from(TMUX_FALLBACK));
        match pane_session(cx, &tmux, pane) {
            Ok(Some(s)) if s == want.as_bytes() => {}
            Ok(_) => return Wrapped::nothing(None),
            Err(e) => return Wrapped::nothing(Some(e)),
        }
        exports.push(("DATG_SESSION", want));
    }
    if let Some(proj) = arg_or_var(cx, 1, "DATG_PROJECT") {
        exports.push(("CLAUDE_PROJECT_DIR", proj));
    }
    let out = match run_verb(cx, &exports) {
        Ok(o) => o,
        Err(e) => return Wrapped::nothing(Some(e)),
    };
    if out.is_empty() {
        return Wrapped::nothing(None);
    }
    let cap = var(cx.env, "DATG_HOOK_CAP")
        .filter(|v| !v.is_empty())
        .unwrap_or(DEFAULT_CAP);
    let (stdout, error) = cap_stage(&out, cap, &cx.checkout.join(SPILL));
    Wrapped {
        stdout,
        exit: 0,
        error,
    }
}

/// Why: the SessionStart context is cut to the cap and the full text is one
/// file away (Bob Dph 2026-11-16, ar-T4w); nothing else is touched.
/// What: the inline `python3 -c` stage over the verb's output `out`, with
/// `cap` the `DATG_HOOK_CAP` text and `spill` the `DATG_FULL` path. Returns
/// what it prints; a raised path prints `out` unchanged.
/// Test: the `sessionstart-*`, `cap-override-*`, `spill-*` and `context-*`
/// golden cases.
pub fn cap_stage(out: &[u8], cap: &str, spill: &Path) -> (Vec<u8>, Option<WrapError>) {
    // Strict stdin decode raises outside the `try`; `|| printf` prints `$OUT`.
    let Ok(raw) = std::str::from_utf8(out) else {
        return (out.to_vec(), None);
    };
    match capped(raw, cap, spill) {
        Ok(Some(doc)) => (doc.into_bytes(), None),
        Ok(None) => (out.to_vec(), None),
        Err(e) => (out.to_vec(), Some(e)),
    }
}

/// `d[key]` on a dict, mutable; `None` for a missing key or a non-dict.
fn dict_get_mut<'a>(v: &'a mut PyValue, key: &str) -> Option<&'a mut PyValue> {
    match v {
        PyValue::Dict(pairs) => pairs.iter_mut().find(|(k, _)| k == key).map(|(_, v)| v),
        _ => None,
    }
}

/// Python `int(text)` as a wide integer; past `i128`, a saturated value of
/// the same sign (only `len(t) <= cap` and `t[:cap]` read it).
fn parse_cap(text: &str) -> Option<i128> {
    let t = py_int_text(text)?;
    Some(t.parse::<i128>().unwrap_or(if t.starts_with('-') {
        i128::MIN / 2
    } else {
        i128::MAX / 2
    }))
}

/// The `try` body: `Ok(None)` where it raises before printing.
fn capped(raw: &str, cap: &str, spill: &Path) -> Result<Option<String>, WrapError> {
    let spill_err = |e: std::io::Error| WrapError::Spill {
        path: spill.to_path_buf(),
        msg: e.to_string(),
    };
    let Ok(mut d) = loads(raw) else {
        return Ok(None);
    };
    let Some(h) = dict_get_mut(&mut d, "hookSpecificOutput") else {
        return Ok(None);
    };
    if !matches!(h, PyValue::Dict(_)) || !is_str(get(h, "hookEventName"), "SessionStart") {
        return Ok(None);
    }
    let Some(t) = dict_get_mut(h, "additionalContext") else {
        return Ok(None);
    };
    let Some(cap) = parse_cap(cap) else {
        return Ok(None);
    };
    let len = match &*t {
        PyValue::Str(s) => s.chars().count(),
        PyValue::List(l) => l.len(),
        PyValue::Dict(p) => p.len(),
        _ => return Ok(None),
    };
    let n = i128::try_from(len).unwrap_or(i128::MAX);
    if n <= cap {
        return Ok(None);
    }
    let PyValue::Str(s) = &*t else {
        // `open(full, "w")` truncates before `write(t)` raises on a non-str.
        return std::fs::File::create(spill)
            .map(|_| None)
            .map_err(spill_err);
    };
    std::fs::write(spill, s.as_bytes()).map_err(spill_err)?;
    let end = if cap >= 0 {
        cap.min(n)
    } else {
        (n + cap).max(0)
    };
    let mut cut: String = s.chars().take(usize::try_from(end).unwrap_or(0)).collect();
    cut.push_str(CUT);
    *t = PyValue::Str(cut);
    Ok(Some(format!("{}\n", dumps(&d, None, true))))
}
