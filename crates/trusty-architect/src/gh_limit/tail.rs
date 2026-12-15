//! The daemon-log half of `gh_limit.poll` (#12294 C4a): the new tail of
//! today's log, refusal blocks and one `gh_limit` alert per block.
//!
//! Why: GitHub refused the daemon's gh calls for hours and nothing in the poll
//! saw it; the poll now reads each new refusal line once.
//! What: [`refusal_alerts`] is the script's `refusal_alerts`: `read_new` (a
//! byte offset in the stamp, midnight rotation, a first run reading only the
//! last 15 minutes), refusals split at 15 quiet minutes, one alert per new
//! block, `until` = last refusal + 10 minutes.
//! Test: `gh_limit_poll_matches_the_freeze_goldens`.

use std::path::Path;

use super::pyconv::{float_or0, int_of};
use super::{GhLimitError, hhmmss, raised};
use crate::classify::alerts::iso;
use crate::classify::{Alert, alert};
use crate::il::json::Json;
use crate::poller::svc_probe::{MAX_READ_BYTES, read_window};
use crate::pystr::{is_space, splitlines};

/// The refusal text the daemon logs.
pub const NEEDLE: &str = "API rate limit already exceeded";
/// `until` = last refusal + this.
pub const COOLDOWN_S: f64 = 600.0;
/// A gap this long between refusals ends a block.
pub const QUIET_S: f64 = 900.0;
/// A first run (no `log` in the stamp) counts only refusals this recent.
pub const FIRST_READ_S: f64 = 900.0;

/// One refusal: `(epoch, component, account)`.
type Refusal = (f64, String, String);

/// `_epoch(line, default)`: the line's leading `%Y-%m-%dT%H:%M:%S` as UTC.
fn epoch(line: &str, default: f64) -> f64 {
    let head: String = line.chars().take(19).collect();
    crate::pystrptime::strptime(&head, "%Y-%m-%dT%H:%M:%S")
        .map_or(default, |(us, _)| us as f64 / 1e6)
}

/// `str.isupper()`: a cased character and no lower-case one.
fn is_upper(s: &str) -> bool {
    s.chars().any(char::is_uppercase) && !s.chars().any(char::is_lowercase)
}

/// `_component(line)`: the module after an upper-case level, else `unknown`.
fn component(line: &str) -> String {
    let rest: String = line.chars().skip(27).collect();
    let parts: Vec<&str> = rest
        .split(is_space)
        .filter(|p| !p.is_empty())
        .take(2)
        .collect();
    if parts.len() >= 2 && is_upper(parts[0]) {
        let p = parts[1].trim_end_matches(':');
        return p.rsplit("::").next().unwrap_or(p).to_owned();
    }
    "unknown".to_owned()
}

/// `_account(line)`: the last path part of `GH_CONFIG_DIR=...`, else `""`.
fn account(line: &str) -> Result<String, GhLimitError> {
    let Some(i) = line.find("GH_CONFIG_DIR=") else {
        return Ok(String::new());
    };
    let head = line[i + 14..].split(',').next().unwrap_or("");
    let first = head
        .split(is_space)
        .find(|p| !p.is_empty())
        .ok_or_else(|| raised("IndexError", "list index out of range"))?;
    let p = first.trim_end_matches('/');
    Ok(p.rsplit('/').next().unwrap_or(p).to_owned())
}

/// `_read_tail`: refusals in the whole lines after `offset`, and the new offset.
/// At most [`MAX_READ_BYTES`] are read per call (#12294); the rest waits for the next poll.
fn read_tail(
    path: &Path,
    offset: i64,
    now: f64,
    filt: Option<f64>,
) -> Result<(Vec<Refusal>, i64), GhLimitError> {
    let Ok(size) = std::fs::metadata(path).map(|m| m.len()) else {
        return Ok((Vec::new(), offset));
    };
    let offset = if (size as i64) < offset { 0 } else { offset };
    // A negative seek is an OSError the script catches.
    let Ok(start) = u64::try_from(offset) else {
        return Ok((Vec::new(), offset));
    };
    // #12294: cap the tail read at 8 MiB; the Python read is unbounded
    let Ok(data) = read_window(path, start, MAX_READ_BYTES) else {
        return Ok((Vec::new(), offset));
    };
    let Some(cut) = data.iter().rposition(|b| *b == b'\n') else {
        return Ok((Vec::new(), offset));
    };
    let text = String::from_utf8_lossy(&data[..=cut]);
    let mut out = Vec::new();
    for raw in splitlines(&text) {
        if !raw.contains(NEEDLE) {
            continue;
        }
        let t = epoch(raw, now);
        if filt.is_none_or(|f| t >= f) {
            out.push((t, component(raw), account(raw)?));
        }
    }
    Ok((out, offset + cut as i64 + 1))
}

/// `int(state.get("offset", 0))`.
fn offset_of(state: &Json) -> Result<i64, GhLimitError> {
    state.get("offset").map_or(Ok(0), int_of)
}

/// `read_new(state, now, logdir)`: refusals appended since the stored offset;
/// updates `log` and `offset`.
fn read_new(state: &mut Json, now: f64, logdir: &Path) -> Result<Vec<Refusal>, GhLimitError> {
    let name = format!("trusty-mpm.log.{}", &iso(now)[..10]);
    let first = state.get("log").is_none();
    let filt = first.then_some(now - FIRST_READ_S);
    let mut found = Vec::new();
    if let Some(old) = state
        .get("log")
        .filter(|l| l.as_str() != Some(name.as_str()))
    {
        let Json::Str(old) = old else {
            return Err(raised(
                "TypeError",
                &format!(
                    "join() argument must be str, bytes, or os.PathLike object, not {}",
                    crate::pystr::py_repr(super::pyconv::type_name(old))
                ),
            ));
        };
        let path = logdir.join(old);
        found = read_tail(&path, offset_of(state)?, now, None)?.0;
        state.set("log", name.as_str());
        state.set("offset", 0i64);
    }
    if first {
        state.set("log", name.as_str());
        state.set("offset", 0i64);
    }
    let (got, offset) = read_tail(&logdir.join(&name), offset_of(state)?, now, filt)?;
    state.set("offset", offset);
    found.extend(got);
    Ok(found)
}

/// One block of refusals.
struct Group {
    first: f64,
    last: f64,
    n: i64,
    /// `(component, count)` in first-seen order (`Counter`).
    comps: Vec<(String, i64)>,
    acct: String,
}

impl Group {
    /// `comps.most_common(1)[0][0]`: the highest count, the first seen on a tie.
    fn top(&self) -> &str {
        let mut best: Option<&(String, i64)> = None;
        for c in &self.comps {
            if best.is_none_or(|b| c.1 > b.1) {
                best = Some(c);
            }
        }
        best.map_or("", |b| b.0.as_str())
    }
}

/// `_groups(found)`: sorted refusals split at gaps of [`QUIET_S`] or more.
fn groups(mut found: Vec<Refusal>) -> Vec<Group> {
    found.sort_by(|a, b| {
        a.0.total_cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    let mut out: Vec<Group> = Vec::new();
    for (t, comp, acct) in found {
        if out.last().is_none_or(|g| t - g.last >= QUIET_S) {
            out.push(Group {
                first: t,
                last: t,
                n: 0,
                comps: Vec::new(),
                acct: String::new(),
            });
        }
        let Some(g) = out.last_mut() else { continue };
        g.last = t;
        g.n += 1;
        if !acct.is_empty() {
            g.acct = acct;
        }
        match g.comps.iter_mut().find(|c| c.0 == comp) {
            Some(c) => c.1 += 1,
            None => g.comps.push((comp, 1)),
        }
    }
    out
}

/// `refusal_alerts(state, now, make_alert, logdir)`: one alert per new block.
///
/// Why: a block of refusals is one event for the Architect, not one per line.
/// What: a group that follows the stored block within [`QUIET_S`] extends it
/// silently (`block_count` grows); any other group starts a block and raises
/// one `gh_limit` alert, fingerprint `block-<int(first)>`. Every group moves
/// `component`, `account`, `last_refusal` and `until` in `state`.
/// Test: `gh_limit_poll_matches_the_freeze_goldens`.
///
/// # Errors
/// What the script raises on a malformed stamp field (`int()`, `float()`).
pub fn refusal_alerts(
    state: &mut Json,
    now: f64,
    logdir: &Path,
) -> Result<Vec<Alert>, GhLimitError> {
    let mut out = Vec::new();
    for g in groups(read_new(state, now, logdir)?) {
        let prev = float_or0(state.get("last_refusal"))?;
        let comp = g.top().to_owned();
        if prev > 0.0 && g.first - prev < QUIET_S {
            let count = state.get("block_count").map_or(Ok(0), int_of)?;
            state.set("block_count", count + g.n);
        } else {
            state.set("block_first", Json::Float(g.first));
            state.set("block_count", g.n);
            let acct = if g.acct.is_empty() {
                String::new()
            } else {
                format!(", {}", g.acct)
            };
            let detail = format!(
                "GitHub refused {} calls (log lines), {} to {} ({comp}{acct}); Architect gh calls paused until {}",
                g.n,
                hhmmss(g.first)?,
                hhmmss(g.last)?,
                hhmmss(g.last + COOLDOWN_S)?
            );
            let fp = format!("block-{}", g.first.trunc() as i64);
            out.push(alert("gh_limit", &fp, &detail, "", "", now));
        }
        let account = if g.acct.is_empty() {
            state
                .get("account")
                .cloned()
                .unwrap_or(Json::Str(String::new()))
        } else {
            Json::Str(g.acct.clone())
        };
        state.set("component", comp.as_str());
        state.set("account", account);
        let last = prev.max(g.last);
        state.set("last_refusal", Json::Float(last));
        state.set("until", Json::Float(last + COOLDOWN_S));
    }
    Ok(out)
}
