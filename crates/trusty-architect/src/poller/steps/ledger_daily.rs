//! #12301 wire-3c: the two once-a-local-day ledger steps, in Rust.
//!
//! Why: `fleet-poll-ledger.py` ran `morning_brief_alerts` and `dream_alerts`
//! in Python; Dt7 retired Decision F2, so they move behind the Rust
//! [`super::ledger_fleet::RustFleetPoll`].
//! What: both read `meta/settings` from the dashboard store over
//! [`DashDeps`] (`morning_brief.read_settings`: a missing document is `{}`),
//! resolve it with [`resolve`] (the zone falls back to `TZ`, then the
//! `/etc/localtime` target), and ask the clock: [`morning_alerts`] is
//! `morning_brief_alerts(state, now)` over [`step`], [`dream_alerts`] is
//! `dream_alerts(state, now)` over [`dream::due`]. Each records the fired
//! local date in `state["morning_brief"]` / `state["dream"]` as the script's
//! `setdefault` does, dry run or not (the shim's caller decides what to keep).
//! A store error, or a mark that is not an object once the step reaches it
//! (the script's `AttributeError`), is the wrapper's `<step> ERROR <Class>:
//! <message>` line, no alert and no state change. Never raises.
//! Test: `morning_brief_fires_once_per_local_day_and_records_the_date`,
//! `morning_brief_store_error_logs_and_leaves_state`,
//! `morning_brief_non_object_mark_fails_loud`,
//! `dream_fires_after_six_thirty_once_per_day`,
//! `dream_store_error_logs_and_leaves_state` (tests/ledger_wire3c.rs).

use std::path::Path;

use serde_json::{Map, Value};

use super::ledger_dash::{DashDeps, class_line};
use super::ledger_fleet::to_json;
use crate::briefs::dream;
use crate::briefs::morning::{host_zone, localtime_target, resolve, step};
use crate::classify::alert;
use crate::dashboard::store::py::PyStoreError;
use crate::il::json::{Json, obj};
use crate::pyjson_load::PyValue;
use crate::pyval::{from_json, type_name};

/// The dream alert's instruction, as `fleet-poll.dream_alerts` writes it.
pub const DREAM_TEXT: &str = "run python3 scripts/dream_catchup.py, then dispatch a research agent to apply the digest \
(local/briefs/dream/<date>-digest.md) to owner/ per .claude/skills/architect-owner-model; then review and commit";

/// `morning_brief.read_settings(root)`: the `meta/settings` body, `None` when absent.
fn settings(d: &DashDeps<'_>, checkout: &Path) -> Result<Option<Value>, String> {
    let store = d
        .open(checkout, Some("poller"))
        .map_err(|e| class_line(&e))?;
    let name = |s: &str| PyValue::Str(s.to_owned());
    match store.get(&name("meta"), &name("settings")) {
        Ok(doc) => Ok(Some(crate::inbox::to_json(&doc.data))),
        Err(PyStoreError::NotFound(_)) => Ok(None),
        Err(e) => Err(class_line(&e)),
    }
}

/// Why: the clock ports take a `serde_json` map, the shim's state is order-kept [`Json`].
/// What: runs `f` over a scratch map holding `state[key]["last"]` (a string
/// only), then mirrors into `state` what the script's
/// `mark = state.setdefault(key, {})` and `mark["last"] = date` did: the key
/// appears only when `f` reached the `setdefault`, and `last` moves only
/// when `f` fired. A mark that exists but is not an object goes in as
/// `null`, which `f` turns into an object only when it reaches the mark:
/// then it is the script's `AttributeError` on `mark.get`; before that
/// (`f` returned early) it is `Ok` with `state` untouched, as in the script.
/// Test: `morning_brief_non_object_mark_fails_loud`.
fn with_mark<T>(
    state: &mut Json,
    key: &str,
    f: impl FnOnce(&mut Map<String, Value>) -> Option<T>,
) -> Result<Option<T>, String> {
    let mut scratch = Map::new();
    // #12301: a non-object mark fails only once the step reaches it (critic round).
    let bad_class = match state.get(key) {
        None => None,
        Some(mark @ Json::Obj(_)) => {
            let mut inner = Map::new();
            if let Some(Json::Str(last)) = mark.get("last") {
                inner.insert("last".to_owned(), Value::String(last.clone()));
            }
            scratch.insert(key.to_owned(), Value::Object(inner));
            None
        }
        Some(other) => {
            scratch.insert(key.to_owned(), Value::Null);
            Some(type_name(&from_json(other)))
        }
    };
    let fired = f(&mut scratch);
    let Some(mark) = scratch.get(key).filter(|m| m.is_object()) else {
        return Ok(fired);
    };
    if let Some(class) = bad_class {
        return Err(format!(
            "AttributeError: '{class}' object has no attribute 'get'"
        ));
    }
    if state.get(key).is_none() {
        state.set(key, Json::Obj(Vec::new()));
    }
    if fired.is_some()
        && let (Some(last), Some(slot)) =
            (mark.get("last").and_then(Value::as_str), state.get_mut(key))
    {
        slot.set("last", last);
    }
    Ok(fired)
}

/// Why: `morning_brief_alerts(state, now)`; the brief fires once per configured day.
/// What: one `morning_brief` alert, fingerprint `morning_brief|<local date>`,
/// detail `start=.. end=.. local=.. tz=..`, a `window` object after
/// `display`; the resolve warnings are logged only when it fires. `tz_env`
/// is `TZ`. See the module docs for errors and state.
/// Test: `morning_brief_fires_once_per_local_day_and_records_the_date`,
/// `morning_brief_store_error_logs_and_leaves_state`.
pub fn morning_alerts(
    d: &DashDeps<'_>,
    checkout: &Path,
    tz_env: Option<&str>,
    state: &mut Json,
    now: f64,
    logged: &mut Vec<String>,
) -> Vec<Json> {
    let found = settings(d, checkout).and_then(|s| {
        let cfg = resolve(s.as_ref(), host_zone(tz_env, localtime_target().as_deref()));
        with_mark(state, "morning_brief", |m| step(m, now, &cfg))
    });
    let due = match found {
        Ok(Some(due)) => due,
        Ok(None) => return Vec::new(),
        Err(line) => {
            logged.push(format!("morning brief ERROR {line}"));
            return Vec::new();
        }
    };
    for w in &due.warnings {
        logged.push(format!("morning brief settings: {w}"));
    }
    let detail = format!(
        "start={} end={} local={} tz={}",
        due.start, due.end, due.time, due.tz
    );
    let fp = format!("morning_brief|{}", due.date);
    let mut a = alert("morning_brief", &fp, &detail, "", "", now);
    a.display = format!(
        "[dashboard]: morning brief due {} {} {}; window {} to {}",
        due.date, due.time, due.tz, due.start, due.end
    );
    let mut row = to_json(&a);
    let s = |v: &str| Json::Str(v.to_owned());
    row.set(
        "window",
        obj([
            ("date", s(&due.date)),
            ("start", s(&due.start)),
            ("end", s(&due.end)),
            ("time", s(&due.time)),
            ("tz", s(&due.tz)),
        ]),
    );
    vec![row]
}

/// Why: `dream_alerts(state, now)`; the dreaming pass is prompted once a local day.
/// What: one `dream` alert at or after 06:30 in the settings zone,
/// fingerprint `dream|<local date>`, detail `<DREAM_TEXT>; local=06:30
/// tz=<zone>`. See the module docs for errors and state.
/// Test: `dream_fires_after_six_thirty_once_per_day`,
/// `dream_store_error_logs_and_leaves_state`.
pub fn dream_alerts(
    d: &DashDeps<'_>,
    checkout: &Path,
    tz_env: Option<&str>,
    state: &mut Json,
    now: f64,
    logged: &mut Vec<String>,
) -> Vec<Json> {
    let found = settings(d, checkout).and_then(|s| {
        let tz = resolve(s.as_ref(), host_zone(tz_env, localtime_target().as_deref())).tz;
        with_mark(state, "dream", |m| dream::due(m, now, tz))
    });
    let (date, time, tz) = match found {
        Ok(Some(due)) => due,
        Ok(None) => return Vec::new(),
        Err(line) => {
            logged.push(format!("dream ERROR {line}"));
            return Vec::new();
        }
    };
    let detail = format!("{DREAM_TEXT}; local={time} tz={tz}");
    let mut a = alert("dream", &format!("dream|{date}"), &detail, "", "", now);
    a.display = format!("[dashboard]: dream pass due {date}: {DREAM_TEXT}");
    vec![to_json(&a)]
}
