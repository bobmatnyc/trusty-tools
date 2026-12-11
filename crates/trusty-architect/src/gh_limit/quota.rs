//! The REST half of `gh_limit.poll` (#12294 C4a): the core quota meter at
//! 50/25/10 % left, the graphql and search 20 % alerts, and the shared
//! quota file.
//!
//! Why: parallel CI watchers drained an account's core quota in minutes; the
//! meter warns at each threshold with the burn rate, and every session can
//! read the latest figures from one file.
//! What: [`low_alerts`] reads each account's `rate_limit` at most once a
//! minute, meters core ([`CORE_THRESHOLDS`], a skipped threshold is marked
//! fired, a new reset window re-arms all), alerts once per window for
//! graphql or search under [`LOW_FRACTION`], records a failed or malformed
//! read as `error` and keeps the last good values; [`write_quota`] rewrites
//! the quota file. [`run_rate_limit`] is the real reader.
//! Known gap: the quota file's `_note` drops the script's internal task id
//! tag (the one recorded departure).
//! Test: `gh_limit_poll_matches_the_freeze_goldens`.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use super::pyconv::{Num, ascii, float_of, float_or0, int_of, num_eq, num_of, type_name};
use super::{GhLimitError, hhmmss, raised};
use crate::classify::alerts::iso;
use crate::classify::{Alert, alert};
use crate::il::json::Json;
use crate::poller::pyfmt::py_g;
use crate::pystr::py_repr;

/// Seconds between two REST reads of one account.
pub const REST_EVERY_S: f64 = 60.0;
/// graphql and search alert under this fraction of the limit.
pub const LOW_FRACTION: f64 = 0.20;
/// Percent of the core limit left at which the meter alerts.
pub const CORE_THRESHOLDS: [i64; 3] = [50, 25, 10];
/// The burn rate is read over the last 15 minutes of the reset window.
pub const BURN_WINDOW_S: f64 = 900.0;
/// The alert's attribution clause.
pub const NO_ATTRIBUTION: &str =
    "heaviest session: not attributable (the poller holds no per-session gh call counts)";
/// The resources with a 20 % alert.
pub const RESOURCES: [&str; 2] = ["graphql", "search"];
/// The quota file's `_note`; the script's text ends with an internal task id tag, dropped here.
pub const QUOTA_NOTE: &str = "GitHub core REST quota per account, written by the fleet poller (scripts/gh_limit.py). `at` is the last good read; `error` is set when the latest read failed.";

/// The reader: `gh api rate_limit`'s `resources` for one config dir, or the
/// exception class it raised.
pub type Reader<'a> = dyn FnMut(&Path) -> Result<Json, String> + 'a;

/// A Python exception caught by the read loop: only its class is kept.
type Caught = String;

fn class(e: GhLimitError) -> Caught {
    e.class
}

/// `d[key]` on a value that must be a dict.
fn index<'j>(d: &'j Json, key: &str) -> Result<&'j Json, Caught> {
    match d {
        Json::Obj(_) => d.get(key).ok_or_else(|| "KeyError".to_owned()),
        _ => Err("TypeError".to_owned()),
    }
}

/// `d.get(key)` on a value that must be a dict.
fn dget<'j>(d: &'j Json, key: &str) -> Result<Option<&'j Json>, Caught> {
    match d {
        Json::Obj(_) => Ok(d.get(key)),
        _ => Err("AttributeError".to_owned()),
    }
}

/// `x or {}`.
fn or_empty(v: Option<&Json>) -> Json {
    v.filter(|v| v.truthy())
        .cloned()
        .unwrap_or(Json::Obj(Vec::new()))
}

/// Python `round(x, 1)`.
fn round1(x: f64) -> f64 {
    format!("{x:.1}").parse().unwrap_or(x)
}

/// `_burn(ent, now, rem, reset)`: calls a minute over the window, `None`
/// until two reads at least 60 s apart; appends the sample.
fn burn(ent: &mut Json, now: f64, rem: i64, reset: i64) -> Result<Option<f64>, Caught> {
    let mut keep: Vec<Json> = Vec::new();
    let samples = ent.get("samples").filter(|s| s.truthy()).cloned();
    for s in samples.as_ref().and_then(Json::as_arr).unwrap_or(&[]) {
        let row = s.as_arr().filter(|r| r.len() >= 3).ok_or("TypeError")?;
        let t = num_of(&row[0]).ok_or("TypeError")?.f();
        if num_eq(&row[2], reset) && now - t <= BURN_WINDOW_S {
            keep.push(s.clone());
        }
    }
    if samples.is_some_and(|s| s.as_arr().is_none()) {
        return Err("TypeError".to_owned());
    }
    keep.push(Json::Arr(vec![
        Json::Float(now),
        Json::Int(rem),
        Json::Int(reset),
    ]));
    let first = keep[0].as_arr().map(<[Json]>::to_vec).unwrap_or_default();
    ent.set("samples", Json::Arr(keep));
    let t0 = num_of(&first[0]).ok_or("TypeError")?.f();
    let dt = now - t0;
    if dt < 60.0 {
        return Ok(None);
    }
    let r0 = num_of(&first[1]).ok_or("TypeError")?.f();
    Ok(Some(round1((r0 - rem as f64).max(0.0) * 60.0 / dt)))
}

/// `_core_alert(name, ent, now, make_alert, d)`: meters one account's core
/// quota into `ent`; the threshold alert, if one is newly crossed.
fn core_alert(name: &str, ent: &mut Json, now: f64, d: &Json) -> Result<Option<Alert>, Caught> {
    let lim = int_of(index(d, "limit")?).map_err(class)?;
    let rem = int_of(index(d, "remaining")?).map_err(class)?;
    let reset = int_of(index(d, "reset")?).map_err(class)?;
    if lim <= 0 || rem < 0 {
        return Err("ValueError".to_owned());
    }
    if !ent.get("reset").is_some_and(|r| num_eq(r, reset)) {
        ent.set("reset", reset);
        ent.set("fired", Json::Arr(Vec::new()));
        ent.set("samples", Json::Arr(Vec::new()));
    }
    let b = burn(ent, now, rem, reset)?;
    let core = Json::Obj(vec![
        ("remaining".into(), Json::Int(rem)),
        ("limit".into(), Json::Int(lim)),
        ("reset".into(), Json::Int(reset)),
        (
            "pct_left".into(),
            Json::Float(round1(100.0 * rem as f64 / lim as f64)),
        ),
        ("burn_per_min".into(), b.map_or(Json::Null, Json::Float)),
        ("at".into(), Json::Float(now)),
    ]);
    ent.set("core", core);
    // `t not in ent["fired"]` is read only for a threshold the remaining quota is under.
    let under: Vec<i64> = CORE_THRESHOLDS
        .into_iter()
        .filter(|t| rem * 100 <= t * lim)
        .collect();
    if under.is_empty() {
        return Ok(None);
    }
    let fired: Vec<Json> = match ent.get("fired") {
        Some(Json::Arr(a)) => a.clone(),
        Some(Json::Obj(m)) if m.is_empty() => Vec::new(),
        Some(_) => return Err("TypeError".to_owned()),
        None => return Err("KeyError".to_owned()),
    };
    let crossed: Vec<i64> = under
        .into_iter()
        .filter(|t| !fired.iter().any(|f| num_eq(f, *t)))
        .collect();
    let Some(thr) = crossed.iter().min().copied() else {
        return Ok(None);
    };
    let mut all: Vec<Json> = Vec::new();
    for v in fired.into_iter().chain(crossed.into_iter().map(Json::Int)) {
        let x = num_of(&v).ok_or("TypeError")?.f();
        if !all.iter().any(|a| num_of(a).is_some_and(|n| n.f() == x)) {
            all.push(v);
        }
    }
    all.sort_by(|a, b| {
        let f = |v: &Json| num_of(v).map_or(0.0, Num::f);
        f(a).total_cmp(&f(b))
    });
    ent.set("fired", Json::Arr(all));
    let rate = match b {
        None => "burn rate not yet known (first read of this window)".to_owned(),
        Some(x) => format!(
            "burn {} calls/min over the last {} min",
            py_g(x),
            BURN_WINDOW_S as i64 / 60
        ),
    };
    let detail = format!(
        "{name} core quota {rem}/{lim} left ({}%, at or under {thr}%), window resets {}; {rate}; {NO_ATTRIBUTION}",
        (100 * rem).div_euclid(lim),
        hhmmss(reset as f64).map_err(class)?
    );
    Ok(Some(alert(
        "gh_limit",
        &format!("quota-{name}-core-{thr}-{reset}"),
        &detail,
        "",
        "",
        now,
    )))
}

/// `100 * rem // lim` and its text.
fn pct_text(rem: Num, lim: Num) -> String {
    match (rem, lim) {
        (Num::Int(r), Num::Int(l)) => (100 * r).div_euclid(l).to_string(),
        _ => crate::poller::pyfmt::py_float_repr((100.0 * rem.f() / lim.f()).floor()),
    }
}

/// One account's read: the core meter, then graphql and search.
fn read_one(
    name: &str,
    ent: &mut Json,
    now: f64,
    res: &Json,
    found: &mut Vec<Alert>,
) -> Result<(), Caught> {
    let core = or_empty(dget(res, "core")?);
    if let Some(a) = core_alert(name, ent, now, &core)? {
        found.push(a);
    }
    if ent.get("alerted").is_none() {
        ent.set("alerted", Json::Obj(Vec::new()));
    }
    for r in RESOURCES {
        let d = or_empty(dget(res, r)?);
        let lim = dget(&d, "limit")?
            .filter(|v| v.truthy())
            .cloned()
            .unwrap_or(Json::Int(0));
        let rem = dget(&d, "remaining")?.cloned().unwrap_or(Json::Null);
        let reset = int_of(&or0(dget(&d, "reset")?)).map_err(class)?;
        let lim = num_of(&lim).ok_or("TypeError")?;
        if lim.f() <= 0.0 || rem == Json::Null {
            continue;
        }
        let rem = num_of(&rem).ok_or("TypeError")?;
        let alerted = ent.get("alerted").cloned().unwrap_or(Json::Null);
        if rem.f() >= lim.f() * LOW_FRACTION || dget(&alerted, r)?.is_some_and(|v| num_eq(v, reset))
        {
            continue;
        }
        if let Some(a) = ent.get_mut("alerted") {
            a.set(r, reset);
        }
        let detail = format!(
            "{name} {r} quota {}/{} left ({}%), window resets {}",
            rem.text(),
            lim.text(),
            pct_text(rem, lim),
            hhmmss(reset as f64).map_err(class)?
        );
        found.push(alert(
            "gh_limit",
            &format!("low-{name}-{r}-{reset}"),
            &detail,
            "",
            "",
            now,
        ));
    }
    Ok(())
}

/// `x or 0`.
fn or0(v: Option<&Json>) -> Json {
    v.filter(|v| v.truthy()).cloned().unwrap_or(Json::Int(0))
}

/// `AttributeError` for a method called on a non-dict.
fn no_attr(v: &Json, attr: &str) -> GhLimitError {
    raised(
        "AttributeError",
        &format!(
            "{} object has no attribute {}",
            py_repr(type_name(v)),
            py_repr(attr)
        ),
    )
}

/// `low_alerts(state, now, make_alert, accounts, reader, quota_file, write_quota)`.
///
/// Why: see the module doc.
/// What: per account with a config dir and no read in the last
/// [`REST_EVERY_S`]: one read, the core meter and the 20 % alerts; a failed
/// read records `{"at": now, "kind": <class>}` and keeps the alerts found
/// before the failure. With any read and `write`, the quota file is rewritten.
/// Test: `gh_limit_poll_matches_the_freeze_goldens`.
///
/// # Errors
/// What the script raises outside its `try`: a malformed `rest` entry or `at`.
pub fn low_alerts(
    state: &mut Json,
    now: f64,
    accounts: &[(String, std::path::PathBuf)],
    reader: &mut Reader<'_>,
    quota: &Path,
    write: bool,
) -> Result<Vec<Alert>, GhLimitError> {
    let mut out = Vec::new();
    if state.get("rest").is_none() {
        state.set("rest", Json::Obj(Vec::new()));
    }
    let mut read = false;
    for (name, cfg) in accounts {
        let rest = state
            .get_mut("rest")
            .ok_or_else(|| raised("KeyError", "'rest'"))?;
        if !matches!(rest, Json::Obj(_)) {
            return Err(no_attr(rest, "setdefault"));
        }
        if rest.get(name).is_none() {
            rest.set(name, Json::Obj(Vec::new()));
        }
        let ent = rest.get_mut(name).ok_or_else(|| raised("KeyError", name))?;
        if !matches!(ent, Json::Obj(_)) {
            return Err(no_attr(ent, "get"));
        }
        if now - float_or0(ent.get("at"))? < REST_EVERY_S || !cfg.is_dir() {
            continue;
        }
        ent.set("at", Json::Float(now));
        read = true;
        let mut found = Vec::new();
        let got = reader(cfg).and_then(|res| read_one(name, ent, now, &res, &mut found));
        match got {
            Ok(()) => {
                ent.remove("error");
            }
            Err(kind) => ent.set(
                "error",
                Json::Obj(vec![
                    ("at".into(), Json::Float(now)),
                    ("kind".into(), Json::Str(kind)),
                ]),
            ),
        }
        out.extend(found);
    }
    if read && write {
        let rest = state.get("rest").cloned().unwrap_or(Json::Obj(Vec::new()));
        write_quota(&rest, now, quota)?;
    }
    Ok(out)
}

/// `_write_quota(rest, now, path)`: the shared quota file, written atomically;
/// a write failure is swallowed.
///
/// # Errors
/// What building a row raises on a malformed stored `core`.
pub fn write_quota(rest: &Json, now: f64, path: &Path) -> Result<(), GhLimitError> {
    let mut rows: Vec<(String, Json)> = Vec::new();
    for (name, ent) in rest.entries() {
        if !matches!(ent, Json::Obj(_)) {
            return Err(no_attr(ent, "get"));
        }
        let Some(c) = ent.get("core").filter(|c| c.truthy()) else {
            continue;
        };
        let Json::Obj(_) = c else {
            return Err(raised("TypeError", "'core' is not a dict"));
        };
        let reset = c
            .get("reset")
            .ok_or_else(|| raised("KeyError", "'reset'"))?;
        let mut row = c.clone();
        row.set("reset_utc", hhmmss(float_of(reset)?)?.as_str());
        row.set("error", ent.get("error").cloned().unwrap_or(Json::Null));
        rows.push((name.clone(), row));
    }
    let doc = Json::Obj(vec![
        ("_note".into(), Json::Str(QUOTA_NOTE.to_owned())),
        ("ts".into(), Json::Float(now)),
        ("ts_utc".into(), Json::Str(iso(now))),
        ("accounts".into(), Json::Obj(rows)),
    ]);
    let text = ascii(&doc.dump_pretty());
    let _ = super::poll::atomic_write(path, &text, true);
    Ok(())
}

/// `_run_rate_limit(cfg_dir)`: `gh api rate_limit` under the account's
/// config dir with no token in the environment; `resources`, or the class of
/// the exception the script would see.
///
/// Why: the REST `rate_limit` read is free; it is the meter's only input.
/// What: `GH_TOKEN` and `GITHUB_TOKEN` removed, `GH_CONFIG_DIR` set, 30 s
/// bound; a non-zero exit is `RuntimeError`, bad JSON `JSONDecodeError`.
/// Test: `gh_limit_poll_matches_the_freeze_goldens` (through a scripted reader).
pub fn run_rate_limit(cfg: &Path) -> Result<Json, String> {
    let mut cmd = Command::new("gh");
    cmd.args(["api", "rate_limit"])
        .env_remove("GH_TOKEN")
        .env_remove("GITHUB_TOKEN")
        .env("GH_CONFIG_DIR", cfg);
    let done = match crate::process::run_bounded(cmd, Duration::from_secs(30)) {
        Ok(done) => done,
        Err(crate::process::RunFailure::Timeout) => return Err("TimeoutExpired".to_owned()),
        Err(crate::process::RunFailure::Spawn(e) | crate::process::RunFailure::Wait(e)) => {
            return Err(crate::writers::os_class(&e).to_owned());
        }
    };
    if !done.status.success() {
        return Err("RuntimeError".to_owned());
    }
    let text = String::from_utf8(done.stdout).map_err(|_| "UnicodeDecodeError".to_owned())?;
    let doc = Json::parse(&text).map_err(|_| "JSONDecodeError".to_owned())?;
    match &doc {
        Json::Obj(_) => doc
            .get("resources")
            .cloned()
            .ok_or_else(|| "KeyError".to_owned()),
        _ => Err("TypeError".to_owned()),
    }
}
