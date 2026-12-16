//! #12301 wire-3e: shadow cycles that pass the whole parity verdict.
//!
//! Why: the per-step rows count in the verdict by default, so a cutover test
//! that needs a passing report must carry ledger evidence for every row.
//! What: each cycle raises one alert per attributed step kind on both sides
//! (same session, kind and fingerprint, inside the cycle's window), carries
//! a Rust state equal to a fresh live state, and a factory tap equal to a
//! fresh Python stamp; no wake on either side. [`seed`] writes `n` such
//! cycles and their live rows into a [`Layout`].

use serde_json::{Map, Value, json};
use trusty_architect::poller::steps::ledger_trace::{LedgerTrace, LiveTrace, PyFactory, TapTrace};
use trusty_architect::sched::Layout;
use trusty_architect::sched::parity::LiveAlert;
use trusty_architect::sched::parity_step::TAP_STEP;
use trusty_architect::sched::parity_step_kinds::{Attribution, STEP_KINDS, attribute};
use trusty_architect::sched::shadow::{EventKey, ShadowAlert, ShadowRecord};

/// The session every fixture alert belongs to.
pub const SESSION: &str = "pm-pass";
/// 2026-11-21T14:00:00Z.
pub const START: i64 = 1_795_269_600;
/// The poll interval of every fixture cycle.
pub const INTERVAL: i64 = 60;

/// The kinds of the attributed steps: one alert of each per cycle.
pub fn step_kinds() -> Vec<&'static str> {
    STEP_KINDS
        .iter()
        .filter(|(s, k, _)| attribute(k) == Attribution::Step(*s))
        .map(|(_, k, _)| *k)
        .collect()
}

/// `t` as `YYYY-MM-DDTHH:MM:SSZ`.
pub fn iso(t: i64) -> String {
    chrono::DateTime::from_timestamp(t, 0)
        .map(|d| d.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .unwrap_or_default()
}

fn fingerprint(slot: i64, kind: &str) -> String {
    format!("{kind}-{slot}")
}

/// The three state keys, the same on both sides.
pub fn state() -> Map<String, Value> {
    match json!({
        "morning_brief": {"last": "2026-11-21"},
        "dream": {"last": "2026-11-21"},
        "exited": {"pm-gone": {"at": "2026-11-21T13:00:00Z"}},
    }) {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

/// A ledger trace whose every row is the same on both sides at `slot`.
pub fn trace(slot: i64) -> LedgerTrace {
    let now_ms = slot * 1000;
    LedgerTrace {
        steps: Vec::new(),
        taps: vec![TapTrace {
            step: TAP_STEP.to_owned(),
            error: None,
            alerts: Vec::new(),
            text: Vec::new(),
            overdue: Vec::new(),
            unparsed: 0,
        }],
        state: Some(state()),
        live: Some(LiveTrace {
            now_ms,
            state: Some(state()),
            state_error: None,
            state_mtime_ms: Some(now_ms - 1000),
            factory: Some(PyFactory {
                ts_ms: now_ms,
                overdue: Vec::new(),
            }),
            factory_error: None,
        }),
        unreadable: 0,
    }
}

/// One passing shadow cycle at `slot`.
pub fn record(slot: i64) -> ShadowRecord {
    let keys: Vec<EventKey> = step_kinds()
        .into_iter()
        .map(|k| EventKey {
            session: SESSION.to_owned(),
            kind: k.to_owned(),
            fingerprint: fingerprint(slot, k),
        })
        .collect();
    ShadowRecord {
        ts: iso(slot),
        job: "poll".into(),
        slot,
        mode: "shadow".into(),
        interval_s: INTERVAL as u64,
        ok: true,
        panes: Some(1),
        new: Some(0),
        woken: Some(0),
        logged: Some(0),
        suppressed: Some(0),
        wake_phrase: Some("none".into()),
        wake_target: None,
        alerts: keys
            .iter()
            .map(|k| ShadowAlert {
                session: k.session.clone(),
                kind: k.kind.clone(),
            })
            .collect(),
        digest_sha: "d".into(),
        band_load15: None,
        pm_intake: None,
        ledger: Some(trace(slot)),
        error: None,
        haiku_woken: None,
        alert_keys: Some(keys),
        woken_keys: None,
    }
}

/// The live rows of the cycle at `slot`, ten seconds into its window.
pub fn live(slot: i64) -> Vec<LiveAlert> {
    step_kinds()
        .into_iter()
        .map(|k| LiveAlert {
            ts: slot + 10,
            key: ShadowAlert {
                session: SESSION.to_owned(),
                kind: k.to_owned(),
            },
            fingerprint: Some(fingerprint(slot, k)),
        })
        .collect()
}

/// `n` passing cycles from [`START`], with their live rows.
pub fn cycles(n: i64) -> (Vec<ShadowRecord>, Vec<LiveAlert>) {
    let slots = (0..n).map(|i| START + i * INTERVAL);
    let records = slots.clone().map(record).collect();
    let rows = slots.flat_map(live).collect();
    (records, rows)
}

/// Writes `records` to the shadow log and `rows` to `alerts.jsonl` of `l`.
///
/// # Errors
/// An I/O or serialization error.
pub fn write(
    l: &Layout,
    records: &[ShadowRecord],
    rows: &[LiveAlert],
) -> Result<(), Box<dyn std::error::Error>> {
    let mut shadow = String::new();
    for r in records {
        shadow += &format!("{}\n", serde_json::to_string(r)?);
    }
    let mut alerts = String::new();
    for a in rows {
        let row = json!({
            "ts": iso(a.ts),
            "session": a.key.session,
            "pane": "",
            "kind": a.key.kind,
            "fingerprint": a.fingerprint,
            "detail": "d",
            "display": "d",
        });
        alerts += &format!("{row}\n");
    }
    std::fs::create_dir_all(l.root.join("inbox"))?;
    std::fs::write(l.shadow_log(), shadow)?;
    std::fs::write(l.alerts(), alerts)?;
    Ok(())
}

/// [`write`]s `n` passing cycles; returns the time just after the last one.
///
/// # Errors
/// As [`write`].
pub fn seed(l: &Layout, n: i64) -> Result<i64, Box<dyn std::error::Error>> {
    let (records, rows) = cycles(n);
    write(l, &records, &rows)?;
    Ok(START + n * INTERVAL)
}
