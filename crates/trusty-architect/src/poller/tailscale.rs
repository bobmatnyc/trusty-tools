//! `tailscale_alerts` of `fleet-poll.py` (#12294 C3, freeze 2b2096bf06).
//!
//! Why: the dashboard's tailnet link dies when Tailscale on the host stops;
//! owner ruling Da2 (2026-12-07) says alert and start it again.
//! What: [`tailscale_alerts`] reads `<cli> status --json`, classifies it
//! ([`ts_state`]) and, for a stopped Tailscale, repairs it (`open -a
//! Tailscale`, a wait of up to 20 s for the CLI, `<cli> up`) at most every
//! 5 minutes, unless the off file exists or the run is dry. The commands run
//! through the caller's [`Run`], so tests script them and nothing here
//! spawns a process. Never `down`, `logout`, `set`, `update` or a kill.
//! Unwired: the Python poller stays the live writer until the cutover (#12301).
//! Known gap: a stored non-number `last_repair` counts as no repair (the
//! script raises `TypeError` in the comparison).
//! Test: `tailscale_matches_the_freeze_goldens`.

use std::path::Path;

use serde_json::{Map, Value};

use crate::classify::{Alert, alert};
use crate::pyjson_load::{PyValue, loads};

/// `TAILSCALE_CLI`: the app bundle's CLI, used when it exists.
pub const TAILSCALE_CLI: &str = "/Applications/Tailscale.app/Contents/MacOS/Tailscale";
/// `TAILSCALE_RETRY_S`: a failed repair is retried at most this often.
pub const RETRY_S: f64 = 300.0;
const STATUS_TIMEOUT: u64 = 5;
const UP_TIMEOUT: u64 = 15;
const OPEN_TIMEOUT: u64 = 10;
/// `TAILSCALE_APP_WAIT_S`.
const APP_WAIT_S: u32 = 20;

/// Runs `argv` with a timeout in whole seconds: the combined stdout and stderr, or
/// the class name of the exception the script would catch (`FileNotFoundError`,
/// `TimeoutExpired`, ...). The exit status is never read.
pub type Run<'a> = &'a mut dyn FnMut(&[String], u64) -> Result<String, String>;

/// `_ts_state(out)`: `running`, `stopped`, `login`, `starting`, or `None`
/// (unreadable).
pub fn ts_state(out: &str) -> Option<&'static str> {
    let bs = match loads(out) {
        Ok(PyValue::Dict(pairs)) => pairs
            .into_iter()
            .rev()
            .find(|(k, _)| k == "BackendState")
            .map(|(_, v)| v)
            .filter(|v| !matches!(v, PyValue::Null)),
        _ => None,
    };
    let Some(bs) = bs else {
        let low = out.to_lowercase();
        return (low.contains("tailscale is stopped") || low.contains("is tailscale running"))
            .then_some("stopped");
    };
    Some(match &bs {
        PyValue::Str(s) if s == "Running" => "running",
        PyValue::Str(s) if s == "NeedsLogin" || s == "NeedsMachineAuth" => "login",
        PyValue::Str(s) if s == "Starting" => "starting",
        _ => "stopped",
    })
}

fn argv(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|p| (*p).to_owned()).collect()
}

/// The repair: `(steps run, status after)`; an error ends it as `error <Class>`.
fn repair(run: Run<'_>, sleep: &mut dyn FnMut(u32), cli: &str) -> (Vec<&'static str>, String) {
    let mut steps = Vec::new();
    let status = argv(&[cli, "status", "--json"]);
    let after = (|| -> Result<String, String> {
        run(&argv(&["open", "-a", "Tailscale"]), OPEN_TIMEOUT)?;
        steps.push("open -a Tailscale");
        let mut waited = 0;
        loop {
            let o = run(&status, STATUS_TIMEOUT)?;
            if ts_state(&o).is_some() && !o.to_lowercase().contains("is tailscale running") {
                break;
            }
            if waited >= APP_WAIT_S {
                return Err("TimeoutExpired".to_owned());
            }
            sleep(2);
            waited += 2;
        }
        run(&argv(&[cli, "up"]), UP_TIMEOUT)?;
        steps.push("tailscale up");
        let o = run(&status, STATUS_TIMEOUT)?;
        Ok(ts_state(&o).unwrap_or("None").to_owned())
    })()
    .unwrap_or_else(|class| format!("error {class}"));
    (steps, after)
}

/// Why: see the module doc.
/// What: the script's decision table, in order: status could not run
/// (fp `cli`); running or starting (clears the state, `[]`); unreadable (fp
/// `unreadable`); needs login (fp `login`); off file (fp `stopped-norepair`);
/// dry run (fp `stopped`); a repair under [`RETRY_S`] ago (its stored fp and
/// detail again); else a repair, recorded in `state["tailscale"]` as
/// `last_repair`, `attempts`, `fp` (`stopped` or `repair-failed-N`), `detail`.
/// `state` `None` is the script's `state=None`: nothing is kept.
/// Test: `tailscale_matches_the_freeze_goldens`.
pub fn tailscale_alerts(
    state: Option<&mut Map<String, Value>>,
    now: f64,
    dry_run: bool,
    run: Run<'_>,
    sleep: &mut dyn FnMut(u32),
    off_file: &Path,
    cli: &str,
) -> Vec<Alert> {
    let mut scratch = Map::new();
    // `state.setdefault("tailscale", {})`: the key exists after any call.
    let st = match state {
        Some(s) => {
            let slot = s
                .entry("tailscale")
                .or_insert_with(|| Value::Object(Map::new()));
            if !slot.is_object() {
                *slot = Value::Object(Map::new());
            }
            slot.as_object_mut().unwrap_or(&mut scratch)
        }
        None => &mut scratch,
    };
    let one = |fp: &str, detail: &str| vec![alert("tailscale", fp, detail, "", "", now)];
    let out = match run(&argv(&[cli, "status", "--json"]), STATUS_TIMEOUT) {
        Ok(o) => o,
        Err(class) => {
            return one(
                "cli",
                &format!(
                    "tailscale status could not run ({class}); not treated as stopped, no repair"
                ),
            );
        }
    };
    match ts_state(&out) {
        Some("running" | "starting") => {
            st.clear();
            return Vec::new();
        }
        None => {
            return one(
                "unreadable",
                "tailscale status gave unreadable output; not treated as stopped, no repair",
            );
        }
        Some("login") => {
            return one(
                "login",
                "Tailscale needs login (key expired or logged out); cannot repair, owner action needed",
            );
        }
        _ => {}
    }
    if off_file.exists() {
        let detail = format!(
            "Tailscale is stopped; repair skipped because {} exists (remove it to allow repair)",
            off_file.display()
        );
        return one("stopped-norepair", &detail);
    }
    if dry_run {
        return one("stopped", "Tailscale is stopped (dry run: no repair run)");
    }
    let last = st.get("last_repair").and_then(Value::as_f64);
    if last.is_some_and(|t| now - t < RETRY_S) {
        let text = |k: &str| st.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
        return one(&text("fp"), &text("detail"));
    }
    let (steps, after) = repair(run, sleep, cli);
    let ran = if steps.is_empty() {
        "nothing".to_owned()
    } else {
        steps.join(" then ")
    };
    let attempts = match st.get("attempts") {
        Some(Value::Number(n)) if n.is_f64() => Value::from(n.as_f64().unwrap_or(0.0) + 1.0),
        Some(Value::Number(n)) => Value::from(n.as_i64().unwrap_or(0) + 1),
        _ => Value::from(1),
    };
    let (fp, detail) = if after == "running" {
        (
            "stopped".to_owned(),
            format!("Tailscale was stopped; ran {ran}; status now running"),
        )
    } else {
        (
            format!("repair-failed-{attempts}"),
            format!(
                "Tailscale was stopped; repair failed (ran {ran}; status after: {after}); retry in 5 min"
            ),
        )
    };
    st.insert("last_repair".to_owned(), Value::from(now));
    st.insert("attempts".to_owned(), attempts);
    st.insert("fp".to_owned(), Value::String(fp.clone()));
    st.insert("detail".to_owned(), Value::String(detail.clone()));
    one(&fp, &detail)
}
