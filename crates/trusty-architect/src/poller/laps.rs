//! Per-step lap timings of a shadow poll cycle (#13397).
//!
//! Why: shadow runs took 60 to 120 s and 14 timed out in parity window W2,
//! but the shadow kept no lap log, so no one could say which step was slow.
//! The live `fleet-poll.py` already writes one `poll-phases.jsonl` record
//! per cycle (its `PhaseTimer`, Tkn row 3).
//! What: [`Laps`] is that timer: [`Laps::lap`] adds the seconds since the
//! previous lap to a named phase, rounded to the millisecond. [`Laps::record`]
//! is the live record, `{"ts", "phases", "total"}`, with the same spacing.
//! [`write_or_warn`] appends it to [`phase_log`] in a shadow run only, and
//! moves a file over [`PHASE_LOG_MAX`] to `.1` first, as the live timer
//! does. A failed write is one log line per session; the cycle goes on.
//! Test: `laps_record_matches_the_live_format`,
//! `shadow_cycle_writes_one_lap_record`,
//! `shadow_cycle_runs_on_when_the_lap_log_cannot_be_written`.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use super::config::Config;
use super::dry_keys::wall_ms;
use crate::classify::alerts::iso;

/// The lap log's file name, as the live poller names it.
pub const PHASE_LOG: &str = "poll-phases.jsonl";
/// Bytes; over it the log moves to `.1` (one generation kept), as live.
pub const PHASE_LOG_MAX: u64 = 5 * 1024 * 1024;

/// One cycle's lap timer.
#[derive(Debug, Clone)]
pub struct Laps {
    start: Instant,
    last: Instant,
    phases: Vec<(&'static str, f64)>,
}

impl Default for Laps {
    fn default() -> Self {
        let now = Instant::now();
        Self {
            start: now,
            last: now,
            phases: Vec::new(),
        }
    }
}

/// Seconds rounded to the millisecond.
fn round3(s: f64) -> f64 {
    (s * 1000.0).round() / 1000.0
}

/// Python's `json.dumps` of a float: `0.0`, not `0`.
fn py_float(s: f64) -> String {
    if s.fract() == 0.0 {
        format!("{s:.1}")
    } else {
        s.to_string()
    }
}

impl Laps {
    /// Adds the time since the previous lap to `name`.
    pub fn lap(&mut self, name: &'static str) {
        let now = Instant::now();
        let dt = now.duration_since(self.last).as_secs_f64();
        self.last = now;
        match self.phases.iter_mut().find(|(n, _)| *n == name) {
            Some((_, s)) => *s = round3(*s + dt),
            None => self.phases.push((name, round3(dt))),
        }
    }

    /// The phase names in lap order.
    pub fn names(&self) -> Vec<&'static str> {
        self.phases.iter().map(|(n, _)| *n).collect()
    }

    /// The live record for a cycle that ended at `ts` (Unix seconds).
    pub fn record(&self, ts: i64) -> String {
        let phases: Vec<String> = self
            .phases
            .iter()
            .map(|(n, s)| format!("\"{n}\": {}", py_float(*s)))
            .collect();
        let total = round3(self.start.elapsed().as_secs_f64());
        format!(
            "{{\"ts\": \"{}\", \"phases\": {{{}}}, \"total\": {}}}",
            iso(ts as f64),
            phases.join(", "),
            py_float(total)
        )
    }
}

/// Where a shadow run keeps its lap log: beside its own dry-run state
/// (`local/meta/shadow/` under the scheduler), else in its shadow dir.
/// `None` outside a shadow run: the live log belongs to the live poller.
pub fn phase_log(config: &Config) -> Option<PathBuf> {
    if !config.shadow {
        return None;
    }
    let dir = config
        .dry_run_state
        .as_deref()
        .and_then(Path::parent)
        .map_or_else(|| config.shadow_dir(), Path::to_path_buf);
    Some(dir.join(PHASE_LOG))
}

/// Appends `record` to `path`, moving a file over [`PHASE_LOG_MAX`] to `.1`.
fn append(path: &Path, record: &str) -> io::Result<()> {
    if fs::metadata(path).is_ok_and(|m| m.len() > PHASE_LOG_MAX) {
        let mut old = path.as_os_str().to_owned();
        old.push(".1");
        fs::rename(path, old)?;
    }
    let mut f = OpenOptions::new().create(true).append(true).open(path)?;
    f.write_all(format!("{record}\n").as_bytes())
}

/// Writes the cycle's lap record in a shadow run. A failure is diagnostics
/// only: the first one in a session (`warned` false) is a log line, the rest
/// are silent, and the cycle never fails on it.
pub fn write_or_warn(config: &Config, laps: &Laps, warned: &mut bool, log: &mut Vec<String>) {
    let Some(path) = phase_log(config) else {
        return;
    };
    let ts = wall_ms().div_euclid(1000);
    match append(&path, &laps.record(ts)) {
        Ok(()) => {}
        Err(e) if !*warned => {
            *warned = true;
            tracing::warn!(error = %e, path = %path.display(), "lap log not written");
            log.push(format!(
                "poll-phases ERROR {}: {e}; lap timings not logged",
                path.display()
            ));
        }
        Err(_) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The record has the live keys, order and spacing; a repeated lap adds.
    #[test]
    fn laps_record_matches_the_live_format() {
        let mut laps = Laps::default();
        for name in ["panes", "pane_scan", "panes"] {
            laps.lap(name);
        }
        assert_eq!(laps.names(), ["panes", "pane_scan"]);
        let rec = laps.record(1_700_000_000);
        assert!(
            rec.starts_with(r#"{"ts": "2023-11-14T22:13:20Z", "phases": {"panes": "#),
            "{rec}"
        );
        let v: serde_json::Value = serde_json::from_str(&rec).unwrap_or_default();
        assert!(v["phases"]["pane_scan"].is_f64(), "{rec}");
        assert!(v["total"].is_f64(), "{rec}");
        assert_eq!(py_float(0.0), "0.0");
        assert_eq!(py_float(46.352), "46.352");
    }
}
