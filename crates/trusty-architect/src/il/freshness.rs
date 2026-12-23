//! `fresh`: whether the ledger was written since the last recorded change.
//!
//! Why: a hook or the poller asks "did the PM update the ledger this turn?"
//! without reading it all. Exit 0 fresh, 1 stale, 2 unreadable, one line out.
//! What: [`fresh`] compares `session.written_epoch` (exact) or `written_at`
//! (minute precision) with `--since` or the floor `stamp.json` recorded, and with
//! `--max-age`. A floor is dropped when a write landed after the stamp's `v`.
//! [`fresh_checked`] adds the act-log rules of `datg.py` at Architect `78fc1e2888`
//! (#12298): an act log that exists but cannot be read is stale, and so is a
//! SESSION block older than the newest act by more than [`FRESH_GAP_S`].
//! Named `freshness` so it never meets the scheduler's `fresh.rs`.
//! Test: `fresh_exit_codes_and_messages`, `since_accepts_iso_and_epoch`,
//! `stamp_floor_dropped_after_a_newer_write`, `fresh_golden_replays_against_the_port`.

use super::act::read_acts_checked;
use super::json::Json;
use super::stamp::{read_json, to_epoch};
use super::store::{Paths, load_state};
use super::time::parse_ts;
use crate::pystr::py_repr;
use crate::pystrptime::strptime;
use crate::pyval::{from_json, py_str, repr};

/// `datg.FRESH_GAP_S`: how far SESSION `written_at` may trail the newest act
/// (#12298); a positive int `config.fresh_gap_s` overrides it per ledger.
pub const FRESH_GAP_S: i64 = 3600;

fn num(j: &Json) -> Option<f64> {
    match j {
        Json::Int(n) => Some(*n as f64),
        Json::Float(f) => Some(*f),
        _ => None,
    }
}

/// `datg.parse_ts` as `strptime` reads it (case-blind literals, Unicode
/// digits), in epoch seconds; the act time of [`fresh_checked`].
fn py_parse_ts(s: &str) -> Option<f64> {
    ["%Y-%m-%dT%H:%MZ", "%Y-%m-%dT%H:%M:%SZ"]
        .iter()
        .find_map(|f| strptime(s, f))
        .map(|(us, _)| us as f64 / 1e6)
}

/// `datg_read.op_fresh` (no act-log rule): `(exit code, message)`. `datg_ready` reads this one.
pub fn fresh(paths: &Paths, since: Option<&str>, max_age: Option<f64>, now: f64) -> (i32, String) {
    verdict(paths, since, max_age, now, None)
}

/// Why: a PM that logs acts but never rewrites its SESSION block looked fresh,
/// and an unreadable act log was read as "no acts" (#12298, Architect
/// `78fc1e2888` and `82c838b8b2`).
/// What: `datg.op_fresh` at `78fc1e2888`: [`fresh`], then stale when an act log
/// exists but cannot be read, when no `written_at` is recorded, when the newest
/// act's time is unreadable, or when it is more than the gap past the write.
/// Each of those verdicts, and a `config.fresh_gap_s` that is not a positive
/// int, pushes one line onto `err` (the CLI's stderr).
/// Test: `fresh_golden_replays_against_the_port` (`tests/fresh_parity.rs`).
pub fn fresh_checked(
    paths: &Paths,
    since: Option<&str>,
    max_age: Option<f64>,
    now: f64,
    err: &mut Vec<String>,
) -> (i32, String) {
    verdict(paths, since, max_age, now, Some(err))
}

/// The newest act's `str(ts)` and its time; or the first unreadable act log and one `cannot read` line per log.
pub(crate) type NewestAct = Result<Option<(String, Option<f64>)>, (String, Vec<String>)>;

/// `newest_act`: the newest act, or the act logs that exist but cannot be read.
// #12294: also read by `ledger::fresh::fresh`, the restart gate's `datg.py fresh`.
pub(crate) fn newest_act(paths: &Paths, now: f64) -> NewestAct {
    let mut errors = Vec::new();
    let acts = read_acts_checked(paths, None, None, Some(1), now, &mut errors);
    if let Some((first, _)) = errors.first() {
        let first = first.display().to_string();
        let lines = errors.iter().map(|(p, e)| {
            let text = crate::writers::errno_text(e, &p.to_string_lossy());
            format!(
                "datg fresh: cannot read act log {} ({text}); stale",
                p.display()
            )
        });
        return Err((first, lines.collect()));
    }
    Ok(acts.last().map(|a| {
        let ts = a
            .get("ts")
            .map_or_else(|| "None".to_owned(), |t| py_str(&from_json(t)));
        let at = py_parse_ts(&ts);
        (ts, at)
    }))
}

/// Python `v == gap` for a JSON scalar.
fn py_eq_int(v: &Json, gap: i64) -> bool {
    match v {
        Json::Int(n) => *n == gap,
        Json::Float(f) => *f == gap as f64,
        Json::Bool(b) => i64::from(*b) == gap,
        _ => false,
    }
}

/// The gap rule once the write passed the floor and `--max-age`.
pub(crate) fn gap_verdict(
    st: &Json,
    written_at: &str,
    w: f64,
    (ts, at): (String, Option<f64>),
    info: &str,
    err: &mut Vec<String>,
) -> (i32, String) {
    let Some(at) = at else {
        err.push(format!(
            "datg fresh: newest act time {} unreadable; SESSION written_at={written_at}; stale",
            py_repr(&ts)
        ));
        return (1, format!("stale: newest act has no readable time; {info}"));
    };
    // `(st.get("config") or {}).get("fresh_gap_s")`; a truthy non-object config raises in Python.
    let raw = st
        .get("config")
        .filter(|c| c.truthy())
        .and_then(|c| c.get("fresh_gap_s"));
    let gap = match raw {
        Some(Json::Int(g)) if *g > 0 => *g,
        _ => FRESH_GAP_S,
    };
    if let Some(v) = raw.filter(|v| !py_eq_int(v, gap)) {
        err.push(format!(
            "datg fresh: config.fresh_gap_s {} is not a positive int; using {gap} s",
            repr(&from_json(v))
        ));
    }
    let lag = at - w;
    if lag > gap as f64 {
        let min = (lag / 60.0).floor() as i64;
        err.push(format!(
            "datg fresh: SESSION written_at={written_at} is {min} min older than the newest act {ts} (gap {} min); write the SESSION block",
            gap / 60
        ));
        return (
            1,
            format!("stale: SESSION block {min} min older than the newest act {ts}; {info}"),
        );
    }
    (0, format!("fresh: {info}"))
}

/// `op_fresh`; `err` is `Some` for the `datg.py` form with the act-log rules.
fn verdict(
    paths: &Paths,
    since: Option<&str>,
    max_age: Option<f64>,
    now: f64,
    mut err: Option<&mut Vec<String>>,
) -> (i32, String) {
    let st = match load_state(paths) {
        Ok(s) => s,
        Err(e) => return (2, format!("unreadable: {e}")),
    };
    let ses = st.get("session").cloned().unwrap_or(Json::Obj(Vec::new()));
    let stamp = read_json(&paths.stamp); // #12298: one `_read_json`, in il::stamp
    let mut floor = match since {
        Some(s) => match to_epoch(s) {
            Ok(f) => Some(f),
            Err(e) => return (2, format!("unreadable: {e}")),
        },
        None => stamp.get("changed_epoch").and_then(num),
    };
    if since.is_none() && stamp.i("v").is_some_and(|sv| st.i("v").unwrap_or(0) > sv) {
        floor = None; // a write landed after the Stop that recorded the change
    }
    // #12298: an act log that exists but cannot be read may hold a newer act: fail closed.
    let act = match err.as_deref_mut() {
        None => None,
        Some(lines) => match newest_act(paths, now) {
            Ok(a) => a,
            Err((first, found)) => {
                lines.extend(found);
                return (1, format!("stale: act log unreadable: {first}"));
            }
        },
    };
    let written_at = ses.s("written_at");
    let Some(w_at) = parse_ts(written_at) else {
        if let (Some(lines), Some((ts, _))) = (err, &act) {
            lines.push(format!(
                "datg fresh: SESSION written_at missing; newest act {ts}; cannot measure the gap, stale"
            ));
        }
        return (1, "stale: no session write recorded".to_owned());
    };
    let exact_epoch = ses.i("written_epoch");
    let (w, exact) = match exact_epoch {
        Some(e) => (e as f64, true),
        None => (w_at as f64, false),
    };
    if !exact && let Some(f) = floor {
        floor = Some(f - f.rem_euclid(60.0)); // written_at has minute precision
    }
    let info = format!("written_at={written_at}");
    if let Some(f) = floor
        && (if exact { w <= f } else { w < f })
    {
        return (
            1,
            format!("stale: state changed after the last write; {info}"),
        );
    }
    if let Some(m) = max_age
        && now - w > m * 60.0
    {
        return (1, format!("stale: write older than {m:?} min; {info}"));
    }
    match (err, act) {
        // #12298: the SESSION block may trail the newest act by the gap only.
        (Some(lines), Some(a)) => gap_verdict(&st, written_at, w, a, &info, lines),
        _ => (0, format!("fresh: {info}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn paths(state: &str, stamp: Option<&str>) -> (tempfile::TempDir, Paths) {
        let t = tempfile::tempdir().unwrap();
        let p = Paths::at(t.path().to_path_buf());
        fs::write(&p.state, state).unwrap();
        if let Some(s) = stamp {
            fs::write(&p.stamp, s).unwrap();
        }
        (t, p)
    }

    const ST: &str = r#"{"code":"tt","v":4,"goals":[],"items":[],"tasks":[],"next":{},"session":{"written_at":"2026-11-20T10:00Z","written_epoch":1000}}"#;

    #[test]
    fn fresh_exit_codes_and_messages() {
        let (_t, p) = paths(ST, None);
        assert_eq!(
            fresh(&p, None, None, 1010.0),
            (0, "fresh: written_at=2026-11-20T10:00Z".into())
        );
        assert_eq!(fresh(&p, None, Some(0.1), 1100.0).0, 1);
        assert_eq!(fresh(&p, None, Some(30.0), 1100.0).0, 0);
        let (_t2, none) = paths("{", None);
        let (code, msg) = fresh(&none, None, None, 0.0);
        assert!(
            code == 2 && msg.starts_with("unreadable: state.json malformed"),
            "{msg}"
        );
        let (_t3, nowrite) = paths(
            &ST.replace("\"written_at\":\"2026-11-20T10:00Z\",", ""),
            None,
        );
        assert_eq!(
            fresh(&nowrite, None, None, 0.0),
            (1, "stale: no session write recorded".into())
        );
    }

    #[test]
    fn since_accepts_iso_and_epoch() {
        let (_t, p) = paths(ST, None);
        assert_eq!(fresh(&p, Some("1000"), None, 0.0).0, 1);
        assert_eq!(fresh(&p, Some("999"), None, 0.0).0, 0);
        assert_eq!(fresh(&p, Some("1970-01-01T00:00Z"), None, 0.0).0, 0);
        assert_eq!(fresh(&p, Some("2026-11-20T10:00Z"), None, 0.0).0, 1);
        let (c, m) = fresh(&p, Some("later"), None, 0.0);
        assert_eq!(
            (c, m.as_str()),
            (
                2,
                "unreadable: bad time 'later'; use ISO YYYY-MM-DDTHH:MMZ or epoch seconds"
            )
        );
    }

    #[test]
    fn stamp_floor_dropped_after_a_newer_write() {
        let (_t, p) = paths(ST, Some(r#"{"v":3,"changed_epoch":2000}"#));
        assert_eq!(
            fresh(&p, None, None, 0.0).0,
            0,
            "v 4 > stamp v 3 drops the floor"
        );
        let (_t2, q) = paths(ST, Some(r#"{"v":4,"changed_epoch":2000}"#));
        assert_eq!(fresh(&q, None, None, 0.0).0, 1);
    }
}
