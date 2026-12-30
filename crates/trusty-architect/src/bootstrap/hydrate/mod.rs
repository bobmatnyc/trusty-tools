//! `hydrate.py`: one compact report of what changed in the fleet since the
//! owner's last chat turn (#12290 W3b-1).
//!
//! Why: before the Architect answers `update?` it must read its own IL, every
//! live PM's IL, the open D/B items and the unread outside messages; one
//! command replaces that read-through.
//! What: read-only. [`resolve_since`] picks the window start (`--since`, else
//! the owner's newest transcript turn, else the newest owner-worded Architect
//! act, else one hour); [`il::il_report`] reads one IL; [`fleet`] lists the
//! live `tm-*` sessions, the dashboard's open D/B rows and the unread MCP
//! messages; [`render`] prints the markdown and [`cli::run`] is the command
//! line. Departures: see [`crate::bootstrap`].
//! Test: `hydrate_goldens_replay_against_the_port`, `tests/hydrate_fail_closed.rs`.

pub mod cli;
mod fleet;
mod il;
mod render;

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::il::Json;
use crate::ilcron::Crash;
use crate::pystr::{ascii_digits, is_digit, is_space, lstrip, py_repr, splitlines, strip};

/// `TIMEOUT`: seconds a datg, dashboard or MCP read may take.
pub(crate) const TIMEOUT: Duration = Duration::from_secs(8);
/// `LOG_TAIL`: bytes of `log.jsonl` read.
pub(crate) const LOG_TAIL: u64 = 1_000_000;
/// Bytes of each transcript read (`last_owner_turn`'s `tail_bytes`).
const TX_TAIL: u64 = 3_000_000;

/// Why a run stops: `ValueError` (exit 2) or an uncaught exception (exit 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fail {
    /// `main`'s `except ValueError`: `hydrate: <text>`, exit 2.
    Value(String),
    /// An exception the script does not catch.
    Crash(Crash),
}

impl From<Crash> for Fail {
    fn from(c: Crash) -> Self {
        Fail::Crash(c)
    }
}

/// What one run reads: the commands, the checkout and the environment.
pub struct Cx<'a> {
    /// The checkout (the script's `REPO`).
    pub repo: PathBuf,
    /// The datg command; `--project REPO --state-dir DIR` and the verb follow.
    pub datg: Vec<String>,
    /// The dashboard command; `list items` follows.
    pub dashboard: Vec<String>,
    /// The MCP command; `list --unread` follows.
    pub mcp: Vec<String>,
    /// The whole environment, passed to every child.
    pub environ: &'a [(String, String)],
    /// `INSTRUCTIONS_TRANSCRIPTS`, else `$HOME/.trusty-tools/trusty-mpm/claude-config/projects`.
    pub transcripts: Option<PathBuf>,
}

/// `re.fullmatch(r"\d+(\.\d+)?" + tail, s)`, with `digits` the bounds of the first run.
fn number_then(s: &str, digits: (usize, usize), tail: &[char]) -> bool {
    let c: Vec<char> = s.chars().collect();
    let body = match tail.is_empty() {
        true => &c[..],
        false => match c.split_last() {
            Some((last, body)) if tail.contains(last) => body,
            _ => return false,
        },
    };
    let n = body.iter().take_while(|x| is_digit(**x)).count();
    if n < digits.0 || n > digits.1 {
        return false;
    }
    match body.get(n) {
        None => true,
        Some('.') => body.len() > n + 1 && body[n + 1..].iter().all(|x| is_digit(*x)),
        Some(_) => false,
    }
}

/// Why: `--since` takes a duration, an epoch or an ISO time.
/// What: `parse_since(s, now)`: `30m|2h|1d` back from `now`, 9-11 digit epoch
/// seconds, else `datetime.fromisoformat` (`Z` as `+00:00`, naive read as UTC).
/// Test: `hydrate_goldens_replay_against_the_port` (`bad-since`, `fleet`).
pub fn parse_since(s: &str, now: f64) -> Result<f64, Fail> {
    let s = strip(s);
    let bad = || {
        Fail::Value(format!(
            "--since must be auto, 30m, 2h, 1d, an ISO time or epoch seconds, got {}",
            py_repr(s)
        ))
    };
    if number_then(s, (1, usize::MAX), &['m', 'h', 'd']) {
        return crate::il::act::parse_dur(&ascii_digits(s))
            .map(|d| now - d)
            .map_err(|_| bad());
    }
    if number_then(s, (9, 11), &[]) {
        return ascii_digits(s).parse::<f64>().map_err(|_| bad());
    }
    crate::dashboard::pending::from_iso(&s.replace('Z', "+00:00"))
        .map(|us| us as f64 / 1e6)
        .ok_or_else(bad)
}

/// `_iso_epoch(ts)`: ISO UTC with a fraction or seconds (`instructions_verify`), else datg's minute or second form.
pub(crate) fn iso_epoch(ts: &str) -> Option<f64> {
    crate::instructions::cite::parse_ts(ts)
        .map(|(ms, _)| ms as f64 / 1000.0)
        .or_else(|| crate::il::time::parse_ts(ts).map(|s| s as f64))
}

/// `_iso_epoch(v)` for a JSON value: a non-string crashes as `re.match` does.
pub(crate) fn iso_epoch_of(v: Option<&Json>) -> Result<Option<f64>, Crash> {
    match v {
        None => Ok(None),
        Some(Json::Str(s)) => Ok(iso_epoch(s)),
        Some(v) => Err(Crash::new(
            "TypeError",
            format!(
                "expected string or bytes-like object, got '{}'",
                crate::ilcron::type_name(v)
            ),
        )),
    }
}

/// `TRIGGER.match(text)`: a bare `update?` or `status?` turn.
fn is_trigger(text: &str) -> bool {
    let c: Vec<char> = lstrip(text).chars().collect();
    let Some(word) = ["update", "status"]
        .iter()
        .find(|w| crate::pystr::starts_with_ci(&c, w))
    else {
        return false;
    };
    let rest: String = c[word.len()..].iter().collect();
    let rest = lstrip(&rest).trim_start_matches('?');
    rest.chars().all(is_space)
}

/// The last `tail` bytes of `path` from a line start, or the whole file.
fn read_tail(path: &Path, tail: u64) -> std::io::Result<Vec<u8>> {
    let mut f = std::fs::File::open(path)?;
    let size = f.metadata()?.len();
    let mut buf = Vec::new();
    if size > tail {
        f.seek(SeekFrom::End(-i64::try_from(tail).unwrap_or(i64::MAX)))?;
        f.read_to_end(&mut buf)?;
        let cut = buf
            .iter()
            .position(|&b| b == b'\n')
            .map_or(buf.len(), |i| i + 1);
        buf.drain(..cut);
    } else {
        f.read_to_end(&mut buf)?;
    }
    Ok(buf)
}

/// `glob(folder/*.jsonl)` newest first by mtime, at most `n`; `None` where `getmtime` fails.
fn newest_jsonl(folder: &Path, n: usize) -> Option<Vec<PathBuf>> {
    let Ok(rd) = std::fs::read_dir(folder) else {
        return Some(Vec::new());
    };
    let mut found = Vec::new();
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || !name.ends_with(".jsonl") {
            continue;
        }
        let p = e.path();
        let t = std::fs::metadata(&p).and_then(|m| m.modified()).ok()?;
        found.push((t, p));
    }
    found.sort_by_key(|x| std::cmp::Reverse(x.0));
    Some(found.into_iter().take(n).map(|(_, p)| p).collect())
}

/// Why: `--since auto` starts at the owner's newest real chat turn.
/// What: `last_owner_turn(folder)`: over the 3 newest transcripts, the
/// newest line that is an owner turn (`instructions_verify.owner_turn`), not
/// a machine wrapper and not a bare `update?`/`status?`; its epoch.
/// Test: `hydrate_goldens_replay_against_the_port` (`auto-transcript`).
pub(crate) fn last_owner_turn(folder: &Path) -> Result<Option<f64>, Crash> {
    let Some(paths) = newest_jsonl(folder, 3) else {
        return Ok(None);
    };
    let mut best: Option<f64> = None;
    for path in paths {
        let Ok(bytes) = read_tail(&path, TX_TAIL) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        // #13875: a secondary user's turn is not the owner's.
        let guarded = crate::secondary::sender::Guarded::scan(text.as_bytes());
        for raw in splitlines(&text).into_iter().rev() {
            if (!raw.contains("\"user\"") && !raw.contains("queued_command"))
                || raw.contains("\"tool_result\"")
            {
                continue;
            }
            let Ok(v) = serde_json::from_str::<serde_json::Value>(raw) else {
                continue;
            };
            let serde_json::Value::Object(d) = &v else {
                let j = Json::parse(raw).unwrap_or(Json::Null);
                return Err(crate::ilcron::no_get(&j));
            };
            let Ok((turn, _)) = crate::instructions::cite::owner_turn(d, &guarded) else {
                continue;
            };
            let machine = crate::instructions::cite::WRAPPERS
                .iter()
                .chain([crate::instructions::intake::RESUME].iter())
                .any(|w| lstrip(&turn).starts_with(w));
            if machine || is_trigger(&turn) {
                continue;
            }
            let stamp = turn_stamp(d)?;
            if let Some(ts) = iso_epoch_of(Some(&stamp))? {
                best = Some(best.map_or(ts, |b| b.max(ts)));
                break;
            }
        }
    }
    Ok(best)
}

/// `d.get("timestamp") or (d.get("attachment") or {}).get("timestamp") or ""`.
fn turn_stamp(d: &serde_json::Map<String, serde_json::Value>) -> Result<Json, Crash> {
    let conv = |v: &serde_json::Value| Json::parse(&v.to_string()).unwrap_or(Json::Null);
    let own = d.get("timestamp").map(conv).filter(Json::truthy);
    if let Some(v) = own {
        return Ok(v);
    }
    let att = d.get("attachment").map(conv).filter(Json::truthy);
    let from_att = match att {
        None => None,
        Some(a @ Json::Obj(_)) => a.get("timestamp").cloned().filter(Json::truthy),
        Some(a) => return Err(crate::ilcron::no_get(&a)),
    };
    Ok(from_att.unwrap_or_else(|| Json::Str(String::new())))
}

/// Why: the report's window and the words naming where it came from.
/// What: `resolve_since(arg, now)`: an explicit `--since`, else the owner's
/// last transcript turn, else the newest Architect act carrying
/// `owner_words`, else `now - 3600`.
/// Test: `hydrate_goldens_replay_against_the_port` (`auto-*`).
pub fn resolve_since(arg: &str, now: f64, cx: &Cx<'_>) -> Result<(f64, String), Fail> {
    if arg != "auto" {
        return Ok((parse_since(arg, now)?, format!("--since {arg}")));
    }
    let Some(tx) = &cx.transcripts else {
        // #12290: no INSTRUCTIONS_TRANSCRIPTS and no HOME refuses (the script reads the password database).
        return Err(Fail::Value(
            "--since auto needs INSTRUCTIONS_TRANSCRIPTS or HOME to find the transcripts".into(),
        ));
    };
    let repo = cx.repo.to_string_lossy();
    let folder = tx.join(repo.replace(['/', '.'], "-"));
    if let Some(t) = last_owner_turn(&folder)? {
        return Ok((t, "Bob's last chat turn".into()));
    }
    let arch = cx.repo.join("local").join("il");
    let (rows, _) = il::run_datg(cx, &arch, &["acts", "--since", "7d", "--json"]);
    let mut newest: Option<&Json> = None;
    for a in rows.rows() {
        if !matches!(a, Json::Obj(_)) {
            return Err(crate::ilcron::no_get(a).into());
        }
        if a.get("owner_words").is_some_and(Json::truthy) {
            newest = Some(a);
        }
    }
    if let Some(a) = newest {
        let ts = a.get("ts").ok_or_else(|| Crash::new("KeyError", "'ts'"))?;
        if let Some(t) = iso_epoch_of(Some(ts))? {
            return Ok((
                t,
                "newest owner act in the Architect IL (no transcript turn found)".into(),
            ));
        }
    }
    Ok((now - 3600.0, "default 1h (no owner turn found)".into()))
}

/// `datetime.fromtimestamp(t, timezone.utc).strftime("%Y-%m-%dT%H:%MZ")`.
pub(crate) fn fmt_min(t: f64) -> String {
    let whole = t.floor();
    let us = ((t - whole) * 1e6).round_ties_even();
    let secs = if us >= 1e6 { whole + 1.0 } else { whole };
    crate::il::time::fmt_min(secs as i64)
}
