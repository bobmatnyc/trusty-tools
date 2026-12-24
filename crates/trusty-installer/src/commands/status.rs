//! `tctl status` — stack summary: installed versions + daemon health (#1316).
//!
//! Why: A quick "what's installed and is it healthy?" command over the whole
//! stable set, sugar over a full `stack health`. It is the operator's at-a-glance
//! view and the data the console / scripts consume via `--json`.
//!
//! What: For each stable-set member, reports the installed version (via
//! `<binary> --version`) and — for daemons — a coarse health verdict (via the
//! shared `probe::probe_member_health` — an HTTP `GET /health` probe since
//! #4246, strategy-aware so process-managed members like trusty-mpm report
//! `unknown` rather than a false `down`).
//! Renders a human table or a `--json` envelope. Returns exit 0 when every
//! daemon is healthy (or absent/unknown-but-reported), 2 when a daemon is down.
//!
//! Test: `tests` covers the report shaping + the overall verdict derivation; the
//! probes are side-effecting (hoisted to `probe`, tested there).

use serde::Serialize;

use super::probe::probe_member_health;
use super::probe_http::ProbeOutcome;
use super::stable_set::{default_scope_with, is_on_host, stable_set, StableMember};
use super::update_engine::installed_version;
use crate::output::render_json;

/// One member's status line.
///
/// Why: Typed per-member status keeps machine output stable + testable.
/// What: `member` crate name; `installed` version or `None`; `health` a coarse
/// verdict string (`healthy`/`stale`/`down`/`not_installed`/`n/a` for non-daemons).
/// Test: `tests::report_serialises`.
#[derive(Clone, Debug, Serialize)]
pub struct MemberStatus {
    /// Crate name.
    pub member: String,
    /// Installed version, or `None` when the binary is absent.
    pub installed: Option<String>,
    /// Coarse health verdict.
    pub health: String,
    /// Whether this member is a daemon (health is `n/a` otherwise).
    pub daemon: bool,
    /// #12486: why the probe itself failed — for an on-demand member, the
    /// spawn error and the child's stderr tail. Omitted from JSON when absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// #10130: an internal member (see `StableMember::internal`). Not
    /// serialized, so the `--json` schema is unchanged; read only by the
    /// verdict, which does not count an absent internal member as missing.
    #[serde(skip)]
    pub internal: bool,
}

/// The aggregate status report.
///
/// Why: `--json` consumers want the rollup + an overall verdict in one object.
/// What: Holds per-member statuses and the overall verdict string.
/// Test: `tests::report_serialises`, `tests::verdict_*`.
#[derive(Clone, Debug, Serialize)]
pub struct StatusReport {
    /// Fixed command tag.
    pub command: &'static str,
    /// Per-member statuses in stable-set order.
    pub members: Vec<MemberStatus>,
    /// Overall verdict: `ready` | `degraded` | `incomplete`.
    pub verdict: &'static str,
}

impl StatusReport {
    /// Build a report and compute the overall verdict.
    ///
    /// Why: One place derives the verdict so the exit code + JSON agree.
    /// What: `degraded` if any daemon is `down`; else `incomplete` if any
    /// non-internal member is not installed (#10130: `tctl install` cannot
    /// remedy an absent internal member); else `ready`.
    /// Test: `tests::verdict_down_is_degraded`, `tests::verdict_missing_is_incomplete`,
    /// `tests::internal_member_absent_does_not_make_verdict_incomplete`,
    /// `tests::a_missing_non_internal_member_still_makes_it_incomplete`.
    fn build(members: Vec<MemberStatus>) -> Self {
        let any_down = members.iter().any(|m| m.daemon && m.health == "down");
        // #10130: an absent internal member is not an incomplete install.
        let any_missing = members.iter().any(|m| m.installed.is_none() && !m.internal);
        let verdict = if any_down {
            "degraded"
        } else if any_missing {
            "incomplete"
        } else {
            "ready"
        };
        Self {
            command: "status",
            members,
            verdict,
        }
    }

    /// Process exit code: 0 ready/incomplete, 2 degraded.
    ///
    /// Why: A monitoring script branches on this; a down daemon is the failure.
    /// What: `2` when `degraded`, else `0` (an incomplete install is not a
    /// runtime failure — `tctl install` is the remedy, not an error here).
    /// Test: `tests::exit_code_reflects_verdict`.
    fn exit_code(&self) -> i32 {
        if self.verdict == "degraded" {
            2
        } else {
            0
        }
    }
}

/// The members `tctl status` reports on: the bare scope (#13770).
///
/// Why: an absent opt-in member is not part of this host's stack, so it must
/// not leave a healthy host `incomplete`.
/// What: [`default_scope_with`] over [`stable_set`], `present` injected.
/// Test: `tests::an_absent_opt_in_member_leaves_status_ready_13770`.
fn swept(present: impl Fn(&StableMember) -> bool) -> Vec<StableMember> {
    default_scope_with(stable_set(), present)
}

/// Handle `tctl status`.
///
/// Why: Phase-1 stack summary (#1316 priority 5).
///
/// What: Probes each stable-set member's installed version and (for daemons)
/// health, builds the report, and renders human or `--json`. Returns the exit code.
///
/// Test: Side-effecting (probes); the report logic is tested via `StatusReport`.
pub fn run(json: bool) -> i32 {
    let mut members = Vec::new();
    for m in swept(is_on_host) {
        let installed = installed_version(&m.binary);
        let (health, daemon, detail) = if m.daemon {
            // #4246: the probe is now typed; `status` renders the flat word.
            let outcome = probe_member_health(&m.binary, m.manage);
            // #12486: a probe that failed (e.g. a spawn) also renders its reason.
            let detail = match &outcome {
                ProbeOutcome::ProbeFailed { detail } => Some(detail.clone()),
                _ => None,
            };
            (outcome.health_string().to_owned(), true, detail)
        } else {
            (
                if installed.is_some() {
                    "n/a"
                } else {
                    "not_installed"
                }
                .to_owned(),
                false,
                None,
            )
        };
        members.push(MemberStatus {
            member: m.crate_name,
            installed,
            health,
            daemon,
            detail,
            internal: m.internal,
        });
    }
    let report = StatusReport::build(members);
    if json {
        // A failed machine-readable write must not exit 0: a monitoring script
        // would read health from the exit code while the JSON never arrived.
        if render_json(&report).is_err() {
            eprintln!("tctl status: failed to write JSON output");
            return 1;
        }
    } else {
        print_human(&report);
    }
    report.exit_code()
}

/// Render the human-readable status table to stdout.
///
/// Why: Operators want an at-a-glance table.
/// What: Prints one aligned row per member + the verdict footer.
/// Test: Side-effect-only; the data is tested via `StatusReport`.
fn print_human(report: &StatusReport) {
    for line in human_lines(report) {
        println!("{line}");
    }
}

/// The lines [`print_human`] prints.
///
/// What: a header, one aligned row per member — followed by an indented
/// `reason:` line when its probe failed (#12486) — and the verdict footer.
/// Test: `tests::human_lines_show_a_failed_probes_reason`.
fn human_lines(report: &StatusReport) -> Vec<String> {
    let mut lines = vec!["tctl status — stack summary".to_owned()];
    for m in &report.members {
        let ver = m.installed.as_deref().unwrap_or("(absent)");
        lines.push(format!("  {:<18} {:<12} {}", m.member, ver, m.health));
        if let Some(detail) = &m.detail {
            lines.push(format!("      reason: {detail}"));
        }
    }
    lines.push(format!(
        "verdict: {} (exit {})",
        report.verdict,
        report.exit_code()
    ));
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(member: &str, installed: Option<&str>, health: &str, daemon: bool) -> MemberStatus {
        MemberStatus {
            member: member.to_owned(),
            installed: installed.map(str::to_owned),
            health: health.to_owned(),
            daemon,
            detail: None,
            internal: false,
        }
    }

    /// Why (#12486): a spawn that failed showed only `down`; the child's own
    /// reason sat in a log nobody was pointed at.
    /// What: a down member with a probe-failure detail renders it on the next
    /// line and in JSON; a healthy member carries no `detail` key.
    /// Test: This is the test.
    #[test]
    fn human_lines_show_a_failed_probes_reason() {
        let report = StatusReport::build(vec![
            MemberStatus {
                detail: Some("exited before binding — child stderr: Error: boom".to_owned()),
                ..ms("trusty-analyze", Some("0.13.1"), "down", true)
            },
            ms("trusty-search", Some("0.20.0"), "healthy", true),
        ]);
        let lines = human_lines(&report);
        assert!(lines[1].contains("trusty-analyze"), "{lines:?}");
        assert!(
            lines[2].contains("reason:") && lines[2].contains("Error: boom"),
            "{lines:?}"
        );
        assert!(lines[3].contains("trusty-search"), "{lines:?}");
        let v = serde_json::to_value(&report).expect("serialises");
        assert!(v["members"][0]["detail"]
            .as_str()
            .is_some_and(|d| d.contains("Error: boom")));
        assert!(v["members"][1].get("detail").is_none(), "{v}");
    }

    /// Why: The JSON envelope is a public contract; pin its shape.
    /// What: Builds a report and asserts the keys.
    /// Test: This is the test.
    #[test]
    fn report_serialises() {
        let report =
            StatusReport::build(vec![ms("trusty-search", Some("0.20.0"), "healthy", true)]);
        let v = serde_json::to_value(&report).expect("serialises");
        assert_eq!(v["command"], "status");
        assert_eq!(v["verdict"], "ready");
        assert_eq!(v["members"][0]["health"], "healthy");
    }

    /// Why: A down daemon must degrade the whole verdict.
    /// What: Builds a report with one down daemon; asserts `degraded`.
    /// Test: This is the test.
    #[test]
    fn verdict_down_is_degraded() {
        let report = StatusReport::build(vec![ms("trusty-search", Some("0.20.0"), "down", true)]);
        assert_eq!(report.verdict, "degraded");
    }

    /// Why: A missing member (but no down daemon) is `incomplete`, not failure.
    /// What: Builds a report with one absent member; asserts `incomplete`.
    /// Test: This is the test.
    #[test]
    fn verdict_missing_is_incomplete() {
        let report = StatusReport::build(vec![ms("tga", None, "not_installed", false)]);
        assert_eq!(report.verdict, "incomplete");
    }

    /// Why: The exit code must track the verdict for monitoring.
    /// What: Asserts 2 for degraded, 0 for ready and incomplete.
    /// Test: This is the test.
    #[test]
    fn exit_code_reflects_verdict() {
        let degraded = StatusReport::build(vec![ms("trusty-search", Some("1.0.0"), "down", true)]);
        assert_eq!(degraded.exit_code(), 2);
        let ready = StatusReport::build(vec![ms("trusty-search", Some("1.0.0"), "healthy", true)]);
        assert_eq!(ready.exit_code(), 0);
        let incomplete = StatusReport::build(vec![ms("tga", None, "not_installed", false)]);
        assert_eq!(incomplete.exit_code(), 0);
    }

    /// Why: an `unknown` health must NOT degrade the verdict (it is not a `down`
    /// daemon). A generic policy pin, not an assertion about any one member —
    /// #4925 made mpm probeable, so the `trusty-mpm` name below is only a label on
    /// a hand-written row; the policy it pins is unchanged.
    /// What: Builds a report with an `unknown` daemon; asserts `ready`.
    /// Test: This is the test.
    #[test]
    fn unknown_health_does_not_degrade() {
        let report = StatusReport::build(vec![ms("trusty-mpm", Some("0.9.0"), "unknown", true)]);
        assert_eq!(report.verdict, "ready");
        assert_eq!(report.exit_code(), 0);
    }

    /// Why (#10130): trusty-events is internal, so `tctl install` cannot place
    /// it; counting it missing left every host `incomplete` forever.
    /// What: a ready daemon beside an absent internal daemon reads `ready`,
    /// exit 0, and the internal row still reports `not_installed` in JSON
    /// with no `internal` key.
    /// Test: This is the test.
    #[test]
    fn internal_member_absent_does_not_make_verdict_incomplete() {
        let report = StatusReport::build(vec![
            ms("trusty-search", Some("0.20.0"), "healthy", true),
            MemberStatus {
                internal: true,
                ..ms("trusty-events", None, "not_installed", true)
            },
        ]);
        assert_eq!(report.verdict, "ready");
        assert_eq!(report.exit_code(), 0);
        let v = serde_json::to_value(&report).expect("serialises");
        assert_eq!(v["members"][1]["health"], "not_installed");
        assert!(v["members"][1].get("internal").is_none(), "{v}");
    }

    /// Why (#13770): with trusty-review absent, every other member healthy
    /// still read `incomplete`.
    /// What: the swept set without trusty-review's binary holds no review
    /// row; rows for it, each installed and healthy, read `ready`, exit 0.
    /// With the binary present the row returns.
    /// Test: This is the test.
    #[test]
    fn an_absent_opt_in_member_leaves_status_ready_13770() {
        let absent = |m: &StableMember| !m.is_opt_in();
        let members: Vec<MemberStatus> = swept(absent)
            .into_iter()
            .map(|m| ms(&m.crate_name, Some("1.0.0"), "healthy", m.daemon))
            .collect();
        assert!(members.iter().all(|m| m.member != "trusty-review"));
        let report = StatusReport::build(members);
        assert_eq!(report.verdict, "ready");
        assert_eq!(report.exit_code(), 0);
        assert!(swept(|_| true)
            .iter()
            .any(|m| m.crate_name == "trusty-review"));
    }

    /// Why (#10130): the internal exemption must not hide a real gap.
    /// What: an absent non-internal member beside an absent internal one
    /// still reads `incomplete`.
    /// Test: This is the test.
    #[test]
    fn a_missing_non_internal_member_still_makes_it_incomplete() {
        let report = StatusReport::build(vec![
            ms("tga", None, "not_installed", false),
            MemberStatus {
                internal: true,
                ..ms("trusty-events", None, "not_installed", true)
            },
        ]);
        assert_eq!(report.verdict, "incomplete");
    }
}
