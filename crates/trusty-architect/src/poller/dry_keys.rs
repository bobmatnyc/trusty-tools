//! The dry run's structured key lines (MB1595 fix round, class B).
//!
//! Why: the shadow record rebuilt `(session, kind)` from each `would alert:`
//! display, and every display that does not have the `[session]: kind:`
//! shape (selftest, owner, dashboard, token) was keyed wrong, so the parity
//! join missed real matches.
//! What: [`alert_key_line`] is `would alert key: {"session","kind",
//! "fingerprint"}`; [`wake_key_lines`] is one `would wake key:` line per
//! woken alert with `haiku` true when no triage rule decided it. The run
//! prints `sched::shadow::KEYS_MARKER` first; `sched::shadow::parse_decision`
//! reads these lines. [`pm_intake_line`] is the PM-intake read's start and
//! end in milliseconds (#13397).
//! Test: `dry_run_prints_structured_alert_and_wake_keys`,
//! `parse_decision_reads_the_pm_intake_line`.

use serde_json::{Value, json};

use super::triage::alert_key;
use crate::classify::Alert;
use crate::sched::parity_race::iso_ms;
use crate::sched::shadow::PM_INTAKE_PREFIX;

/// The wall clock in Unix ms; 0 before the epoch, which no host runs at.
pub fn wall_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// The `shadow pm intake:` line for a read from `start_ms` to `end_ms`,
/// indented like the run's other dry-run lines (#13397).
pub fn pm_intake_line(start_ms: i64, end_ms: i64) -> String {
    let v = json!({"ts": iso_ms(start_ms), "end": iso_ms(end_ms)});
    format!("  {PM_INTAKE_PREFIX}{v}")
}

fn key_json(a: &Alert) -> Value {
    json!({"session": a.session, "kind": a.kind, "fingerprint": a.fingerprint})
}

/// The `would alert key:` line for `a`, indented like the run's other
/// dry-run lines.
pub fn alert_key_line(a: &Alert) -> String {
    format!("  would alert key: {}", key_json(a))
}

/// One `would wake key:` line per `woken` alert; `haiku_keys` holds the
/// [`alert_key`]s of the Haiku-path ones.
pub fn wake_key_lines(woken: &[Alert], haiku_keys: &[String]) -> Vec<String> {
    woken
        .iter()
        .map(|a| {
            let mut v = key_json(a);
            v["haiku"] = haiku_keys.contains(&alert_key(a)).into();
            format!("  would wake key: {v}")
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classify::alert;
    use crate::sched::shadow::{KEYS_MARKER, ShadowAlert, parse_decision};

    #[test]
    fn dry_run_prints_structured_alert_and_wake_keys() {
        let mut sf = alert("selftest_fail", "a,b", "a, b", "", "", 0.0);
        sf.display = "[runtime selftest]: failing: a, b".to_owned();
        let pm = alert("pm_message", "915b9b", "done: x", "mcp:tm-a", "", 0.0);
        let mut out = vec![format!("  {KEYS_MARKER}")];
        for a in [&sf, &pm] {
            out.push(format!("  would alert: {}", a.display));
            out.push(alert_key_line(a));
        }
        out.push("x panes=3 new=2 woken=2 logged=0 suppressed=0 wake=none".to_owned());
        out.extend(wake_key_lines(&[sf.clone(), pm.clone()], &[alert_key(&sf)]));
        let d = parse_decision(&out.join("\n"));
        let want = |s: &str, k: &str| ShadowAlert {
            session: s.to_owned(),
            kind: k.to_owned(),
        };
        assert_eq!(
            d.alerts,
            [want("", "selftest_fail"), want("mcp:tm-a", "pm_message")]
        );
        let keys = d.keys.unwrap_or_default();
        assert_eq!(keys[1].fingerprint, "915b9b");
        let woken = d.woken_keys.unwrap_or_default();
        assert_eq!(
            woken.iter().map(|w| w.haiku).collect::<Vec<_>>(),
            [true, false]
        );
        assert_eq!(woken[1].key, keys[1]);
    }

    /// #13397: the intake line round-trips to the record's [`PmIntake`].
    ///
    /// [`PmIntake`]: crate::sched::shadow::PmIntake
    #[test]
    fn parse_decision_reads_the_pm_intake_line() {
        let start = 1_700_000_045_123;
        let out = format!(
            "  {KEYS_MARKER}\n{}\nx panes=1 new=0 woken=0 logged=0 suppressed=0 wake=none",
            pm_intake_line(start, start + 7)
        );
        let got = parse_decision(&out).pm_intake.map(|p| (p.ts, p.end));
        let want = ("2023-11-14T22:14:05.123Z", "2023-11-14T22:14:05.130Z");
        assert_eq!(got, Some((want.0.to_owned(), want.1.to_owned())));
        // An unreadable line leaves the intake unknown.
        let bad = format!("  {PM_INTAKE_PREFIX}{{\"ts\": 1}}");
        assert_eq!(parse_decision(&bad).pm_intake, None);
    }
}
