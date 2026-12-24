//! `tctl stack doctor [<member>]` — deep diagnostic sweep (DOC-4).
//!
//! Why: `stack health` answers "is it up?"; `stack doctor` answers "why isn't
//! it?" by collecting per-member diagnostics: a health probe PLUS binary-on-PATH,
//! plist-installed, port-recorded, and installed-version checks. Scoping to a
//! single member focuses the sweep when triaging one daemon.
//!
//! What: for each in-scope daemon member, runs the strategy-aware health probe
//! and the four diagnostic checks, builds a [`DoctorReport`], and renders a human
//! drill-down or `--json` envelope. Returns exit 0 when every member is OK
//! (binary present + a determined, not-`down` health), 4 when the worst member
//! is merely undetermined, 2 otherwise.
//!
//! Test: `tests` covers the per-member check aggregation (`MemberDoctor::ok`),
//! the report verdict, and the unknown-member error path; the filesystem/PATH
//! probes are side-effecting.
//!
//! #4847: a member whose health is `unknown` no longer counts as OK. It is
//! neither a pass nor a failure, so it has its own verdict (`undetermined`) and
//! its own exit code (4), leaving exit 2 to mean a member is genuinely broken.
//!
//! #13675: the trusty-browser broker is listed under `brokers`, not `members`
//! — it is not a daemon member (see [`super::broker`]). Its row folds into the
//! verdict by the same rule as a member row: `down` degrades, `unknown` is
//! undetermined, every other word changes nothing.

use std::collections::HashMap;

use serde::Serialize;

use crate::commands::deployment_record::{
    audit_for_rollup, fold_verdict, print_human as print_deployment, running_of, DeploymentAudit,
    RunningVersion,
};
use crate::commands::plist_label::plist_path_for;
use crate::commands::probe::{health_str, probe_member_health};
use crate::commands::stable_set::{
    daemon_members, default_scope_with, is_on_host, ManageStrategy, StableMember,
};
use crate::commands::update_engine::installed_version;
use crate::output::render_json;

use super::broker::{diagnose_browser_broker, is_broker_name, BrokerDoctor};

/// Per-member diagnostic result.
///
/// Why: a typed record keeps the `--json` drill-down stable + testable and lets
/// `ok` be derived in one place.
/// What: the member's name, health verdict, and the four boolean/Option checks.
/// `plist_installed` is `None` for non-launchd members (the check does not apply).
/// Test: `tests::member_ok_*`.
#[derive(Clone, Debug, Serialize)]
pub struct MemberDoctor {
    /// Crate name.
    pub member: String,
    /// Strategy-aware health verdict.
    pub health: String,
    /// Whether the binary is on PATH.
    pub on_path: bool,
    /// Whether the launchd plist is installed (`None` = check N/A for this member).
    pub plist_installed: Option<bool>,
    /// Whether a daemon address is recorded (port reachable proxy).
    pub port_recorded: bool,
    /// Installed version, or `None` when absent.
    pub version: Option<String>,
}

impl MemberDoctor {
    /// Whether this member's diagnostics FAILED.
    ///
    /// Why: the report verdict + exit code reduce over this and
    /// [`MemberDoctor::undetermined`].
    /// What: failed iff the binary is missing from PATH OR its health is `down`.
    /// Absent plist / unrecorded port are reported but not fatal (a member may
    /// be stopped intentionally).
    /// Test: `tests::member_ok_requires_path_and_not_down`.
    pub fn failed(&self) -> bool {
        !self.on_path || self.health == health_str::DOWN
    }

    /// Whether this member's health could not be determined (#4847).
    ///
    /// Why: `unknown` means the probe could not tell, which is neither a pass
    /// nor a failure. Folding it into either one throws away the only fact the
    /// row carries.
    /// What: undetermined iff the member did not fail AND its health is
    /// `unknown` — a member off PATH is already a failure and stays one.
    /// Test: `tests::member_unknown_is_undetermined_not_ok`.
    pub fn undetermined(&self) -> bool {
        !self.failed() && self.health == health_str::UNKNOWN
    }

    /// Whether this member passed its diagnostics.
    ///
    /// Why: the human row and the verdict both need "passed" to mean passed —
    /// before #4847 it also meant "we could not tell", which is what made the
    /// green verdict unfalsifiable for an `unknown` member.
    /// What: OK iff the member neither failed nor is undetermined.
    /// Test: `tests::member_ok_requires_path_and_not_down`,
    /// `tests::member_unknown_is_undetermined_not_ok`.
    pub fn ok(&self) -> bool {
        !self.failed() && !self.undetermined()
    }
}

/// The aggregate doctor report.
///
/// Why: `--json` consumers want the per-member drill-down + verdict together.
/// What: holds the per-member records + overall verdict.
/// Test: `tests::report_verdict_*`.
#[derive(Clone, Debug, Serialize)]
pub struct DoctorReport {
    /// Fixed command tag.
    pub command: &'static str,
    /// Per-member diagnostics in stable-set order.
    pub members: Vec<MemberDoctor>,
    /// Overall verdict: `ok` | `undetermined` | `degraded`.
    pub verdict: &'static str,
    /// #10607: what is installed against what install placed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deployment: Option<DeploymentAudit>,
    /// #13675: socket-probed broker rows, kept out of the daemon `members`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub brokers: Vec<BrokerDoctor>,
}

impl DoctorReport {
    /// Build the report and derive the verdict.
    ///
    /// Why: one place derives the verdict so JSON + exit code agree.
    /// What: worst-wins over the per-member states — `degraded` when any member
    /// failed, else `undetermined` when any member's health could not be
    /// determined (#4847), else `ok`.
    /// Test: `tests::report_verdict_degraded`,
    /// `tests::report_verdict_undetermined`.
    fn build(members: Vec<MemberDoctor>) -> Self {
        let verdict = if members.iter().any(MemberDoctor::failed) {
            "degraded"
        } else if members.iter().any(MemberDoctor::undetermined) {
            "undetermined"
        } else {
            "ok"
        };
        Self {
            command: "stack doctor",
            members,
            verdict,
            deployment: None,
            brokers: Vec::new(),
        }
    }

    /// Fold the broker rows into the verdict (#13675).
    ///
    /// Why: a broker row answers to the doctor's member rule, which does not
    /// read `required` — an OPTIONAL daemon such as trusty-console degrades the
    /// verdict when `down`, and so does a configured, unreachable broker.
    /// What: any `down` broker makes the verdict `degraded`; else any `unknown`
    /// broker turns an `ok` verdict `undetermined`. Other words change nothing.
    /// Test: `tests::broker_rows_fold_into_the_verdict`.
    fn with_brokers(mut self, brokers: Vec<BrokerDoctor>) -> Self {
        if brokers.iter().any(BrokerDoctor::failed) {
            self.verdict = "degraded";
        } else if self.verdict == "ok" && brokers.iter().any(BrokerDoctor::undetermined) {
            self.verdict = "undetermined";
        }
        self.brokers = brokers;
        self
    }

    /// Fold the deployment audit into the verdict (#10607).
    ///
    /// Why: the same reason as `HealthReport::with_deployment`.
    /// What: drift is `degraded`; an audit that could not tell is `undetermined`.
    /// Test: `tests::drift_degrades_an_ok_report`.
    fn with_deployment(mut self, audit: DeploymentAudit) -> Self {
        self.verdict = fold_verdict(self.verdict, &audit);
        self.deployment = Some(audit);
        self
    }

    /// Process exit code: 0 ok, 2 degraded, 4 undetermined.
    ///
    /// Why: triage scripts branch on this, and the sweep that determined nothing
    /// must not hand them a 0 (#4847). Giving `undetermined` its own code keeps
    /// exit 2 meaning a member is actually broken.
    /// What: `2` when `degraded`, `4` when `undetermined`, else `0`.
    /// Test: `tests::report_verdict_degraded`,
    /// `tests::report_verdict_undetermined`.
    fn exit_code(&self) -> i32 {
        match self.verdict {
            "degraded" => 2,
            "undetermined" => 4,
            _ => 0,
        }
    }
}

/// Collect diagnostics for a single member.
///
/// Why: isolating the per-member probe keeps `run_doctor` a thin loop.
/// What: runs the health probe + the four checks (PATH, plist, recorded address,
/// version). `plist_installed` is only checked for launchd members.
/// #10607: also returns what the probe said about the running version.
/// Test: side-effecting (PATH/FS); the `ok` reduction is unit-tested.
fn diagnose(m: &StableMember) -> (MemberDoctor, RunningVersion) {
    // #4246: typed probe; the doctor row renders the flat word.
    let outcome = probe_member_health(&m.binary, m.manage);
    let on_path = which::which(&m.binary).is_ok();
    let plist_installed = match m.manage {
        ManageStrategy::Launchd => Some(
            plist_path_for(&m.binary)
                .map(|p| p.exists())
                .unwrap_or(false),
        ),
        // #6290, #6350: a retired member needs no plist, so "is one installed"
        // has no answer to give. Evicting a plist an OLDER install left behind
        // is `tctl install` / `tctl upgrade`'s eviction, not a doctor row.
        ManageStrategy::OwnVerb | ManageStrategy::None => None,
    };
    let port_recorded = matches!(
        trusty_common::read_daemon_addr(&m.binary),
        Ok(Some(a)) if !a.is_empty()
    );
    let row = MemberDoctor {
        health: outcome.health_string().to_owned(),
        on_path,
        plist_installed,
        port_recorded,
        version: installed_version(&m.binary),
        member: m.crate_name.clone(),
    };
    (row, running_of(m, &outcome))
}

/// The daemons an unscoped `tctl stack doctor` diagnoses (#13770).
///
/// Why: an absent opt-in daemon is off `PATH`, which fails its row and turns a
/// healthy stack `degraded`. vmtest-harness derives its daemon-liveness set
/// from this member table.
/// What: [`default_scope_with`] over [`daemon_members`], `present` injected.
/// Test: `tests::an_absent_opt_in_daemon_leaves_doctor_ok_13770`.
fn unscoped(present: impl Fn(&StableMember) -> bool) -> Vec<StableMember> {
    default_scope_with(daemon_members(), present)
}

/// Handle `tctl stack doctor [<member>]`.
///
/// Why: Phase-2 deep diagnostic sweep (DOC-4).
/// What: resolves the in-scope daemon members (all, or the one named — unknown →
/// exit 3), diagnoses each, builds + renders the report, returns the exit code.
/// #13675: an unscoped sweep, or one naming trusty-browser, adds the broker row.
/// #13770: an unscoped sweep is [`unscoped`]; a named member is still found.
/// Test: side-effecting; the aggregation is tested via `DoctorReport`/`MemberDoctor`.
pub fn run_doctor(member: Option<&str>, json: bool) -> i32 {
    // #13675: the broker row rides along unscoped, or alone when named.
    let with_broker = member.is_none_or(is_broker_name);
    let scoped: Vec<StableMember> = match member {
        None => unscoped(is_on_host),
        Some(name) => {
            let found: Vec<StableMember> = daemon_members()
                .into_iter()
                .filter(|m| m.crate_name == name || m.binary == name)
                .collect();
            if found.is_empty() && !with_broker {
                if json {
                    let _ = render_json(&serde_json::json!({
                        "command": "stack doctor",
                        "error": format!("unknown daemon member: {name}"),
                    }));
                } else {
                    eprintln!("tctl stack doctor: unknown daemon member: {name}");
                }
                return 3;
            }
            found
        }
    };

    let mut running: HashMap<String, RunningVersion> = HashMap::new();
    let mut members: Vec<MemberDoctor> = Vec::with_capacity(scoped.len());
    for m in &scoped {
        let (row, now) = diagnose(m);
        if row.health != health_str::NOT_INSTALLED {
            running.insert(row.member.clone(), now);
        }
        members.push(row);
    }
    let mut audit = audit_for_rollup(&running);
    if member.is_some() {
        let names: Vec<String> = members.iter().map(|m| m.member.clone()).collect();
        audit = audit.scoped_to(&names);
    }
    let brokers = if with_broker {
        vec![diagnose_browser_broker()]
    } else {
        Vec::new()
    };
    let report = DoctorReport::build(members)
        .with_deployment(audit)
        .with_brokers(brokers);
    if json {
        if render_json(&report).is_err() {
            eprintln!("tctl stack doctor: failed to write JSON output");
            return 1;
        }
    } else {
        print_human(&report);
    }
    report.exit_code()
}

/// Render the human-readable doctor drill-down.
///
/// Why: operators want a readable per-member breakdown.
/// What: prints each member's checks + the verdict footer.
/// Test: side-effect-only; the data is tested via the report structs.
fn print_human(report: &DoctorReport) {
    println!("tctl stack doctor");
    for m in &report.members {
        let plist = match m.plist_installed {
            Some(true) => "plist:yes",
            Some(false) => "plist:NO",
            None => "plist:n/a",
        };
        let ver = m.version.as_deref().unwrap_or("(absent)");
        println!(
            "  {:<18} {:<12} path:{} {} port:{} health:{}",
            m.member,
            ver,
            if m.on_path { "yes" } else { "NO" },
            plist,
            if m.port_recorded { "yes" } else { "no" },
            m.health,
        );
    }
    for b in &report.brokers {
        let ver = b.version.as_deref().unwrap_or("(absent)");
        let socket = b
            .socket
            .as_deref()
            .map_or_else(|| "(no home)".to_owned(), |p| p.display().to_string());
        println!(
            "  {:<18} {:<12} broker socket:{} health:{}",
            b.member, ver, socket, b.health,
        );
    }
    if let Some(audit) = &report.deployment {
        print_deployment(audit);
    }
    println!("verdict: {} (exit {})", report.verdict, report.exit_code());
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Why: #10607 — a report whose members all pass still answers for the
    /// deployment.
    /// What: drift degrades an `ok` report to exit 2; an undetermined audit is exit 4.
    /// Test: This is the test.
    #[test]
    fn drift_degrades_an_ok_report() {
        let audit = |state| DeploymentAudit {
            state,
            findings: Vec::new(),
        };
        let row = MemberDoctor {
            member: "trusty-search".to_owned(),
            health: health_str::HEALTHY.to_owned(),
            on_path: true,
            plist_installed: Some(true),
            port_recorded: true,
            version: Some("1.0.0".to_owned()),
        };
        let report = || DoctorReport::build(vec![row.clone()]);
        assert_eq!(report().with_deployment(audit("clean")).exit_code(), 0);
        assert_eq!(report().with_deployment(audit("drifted")).exit_code(), 2);
        assert_eq!(
            report().with_deployment(audit("undetermined")).exit_code(),
            4
        );
    }

    fn md(member: &str, health: &str, on_path: bool) -> MemberDoctor {
        MemberDoctor {
            member: member.to_owned(),
            health: health.to_owned(),
            on_path,
            plist_installed: Some(true),
            port_recorded: true,
            version: Some("1.0.0".to_owned()),
        }
    }

    /// Why (#13770): an absent trusty-review was off `PATH`, which failed its
    /// row and turned a healthy stack `degraded`.
    /// What: the unscoped sweep without review's binary holds no review row;
    /// healthy on-PATH rows for it read `ok`, exit 0. With the binary present
    /// the row returns.
    /// Test: This is the test.
    #[test]
    fn an_absent_opt_in_daemon_leaves_doctor_ok_13770() {
        let rows: Vec<MemberDoctor> = unscoped(|m| !m.is_opt_in())
            .iter()
            .map(|m| md(&m.crate_name, "healthy", true))
            .collect();
        assert!(rows.iter().all(|r| r.member != "trusty-review"));
        let report = DoctorReport::build(rows);
        assert_eq!(report.verdict, "ok");
        assert_eq!(report.exit_code(), 0);
        assert!(unscoped(|_| true)
            .iter()
            .any(|m| m.crate_name == "trusty-review"));
    }

    /// Why: `ok` must require the binary on PATH AND health not `down`; an
    /// intentionally-stopped daemon (absent port) is reported, not failed.
    /// What: asserts the truth table for `ok`.
    /// Test: This is the test.
    #[test]
    fn member_ok_requires_path_and_not_down() {
        assert!(md("a", "healthy", true).ok());
        assert!(!md("a", "healthy", false).ok()); // not on PATH
        assert!(!md("a", "down", true).ok()); // down
        assert!(md("a", "healthy", false).failed());
        assert!(md("a", "down", true).failed());
        assert!(!md("a", "healthy", true).failed());
    }

    /// Why: #4847 — `unknown` health used to satisfy `ok`, so a member the probe
    /// could not read at all advanced a green verdict. It must now be its own
    /// state: not a pass, not a failure.
    /// What: an on-PATH member with `unknown` health is neither `ok` nor
    /// `failed`, and IS `undetermined`. A member that is off PATH stays a
    /// failure whatever its health word says, so it is never undetermined.
    /// Test: This is the test.
    #[test]
    fn member_unknown_is_undetermined_not_ok() {
        let m = md("trusty-mpm", "unknown", true);
        assert!(!m.ok());
        assert!(!m.failed());
        assert!(m.undetermined());

        let absent = md("trusty-mpm", "unknown", false);
        assert!(absent.failed());
        assert!(!absent.undetermined());
    }

    /// Why: the JSON envelope is a contract; pin its shape.
    /// What: builds a report and asserts keys.
    /// Test: This is the test.
    #[test]
    fn report_serialises() {
        let r = DoctorReport::build(vec![md("trusty-search", "healthy", true)]);
        let v = serde_json::to_value(&r).expect("serialises");
        assert_eq!(v["command"], "stack doctor");
        assert_eq!(v["verdict"], "ok");
        assert_eq!(v["members"][0]["on_path"], true);
        assert_eq!(v["members"][0]["plist_installed"], true);
    }

    /// Why: any not-ok member degrades the verdict + exit code.
    /// What: a down member → `degraded`, exit 2.
    /// Test: This is the test.
    #[test]
    fn report_verdict_degraded() {
        let r = DoctorReport::build(vec![
            md("trusty-search", "healthy", true),
            md("trusty-memory", "down", true),
        ]);
        assert_eq!(r.verdict, "degraded");
        assert_eq!(r.exit_code(), 2);
    }

    /// Why: the module header has claimed this path was covered since the file
    /// was written, and no test called `run_doctor` at all. An unmatched
    /// name must exit 3, and — since the scope is `daemon_members` — a real but
    /// NON-daemon stable-set member (`tga`) must be rejected the same way
    /// rather than silently sweeping the whole stack.
    /// What: asserts exit 3 for a bogus name and for `tga`. Both return before
    /// `diagnose`, so no PATH/filesystem probe runs.
    /// Test: This is the test.
    #[test]
    fn unknown_member_exits_3() {
        assert_eq!(run_doctor(Some("not-a-daemon"), true), 3);
        assert_eq!(run_doctor(Some("not-a-daemon"), false), 3);
        assert_eq!(run_doctor(Some("tga"), true), 3);
    }

    /// Why: an all-ok sweep is `ok`, exit 0.
    /// What: two healthy members → `ok`.
    /// Test: This is the test.
    #[test]
    fn report_verdict_ok() {
        let r = DoctorReport::build(vec![
            md("trusty-search", "healthy", true),
            md("trusty-mpm", "healthy", true),
        ]);
        assert_eq!(r.verdict, "ok");
        assert_eq!(r.exit_code(), 0);
    }

    /// Why: #4847 — this exact sweep (every member healthy except one reporting
    /// `unknown`) is what the issue observed exiting 0 with verdict `ok`. It
    /// must now be visibly not-green, and it must not claim `degraded` either,
    /// which would report a broken daemon that nobody observed.
    /// What: healthy + unknown → `undetermined`, exit 4. Adding a `down` member
    /// takes it to `degraded`/exit 2, so a real failure still outranks it.
    /// Test: This is the test.
    #[test]
    fn report_verdict_undetermined() {
        let r = DoctorReport::build(vec![
            md("trusty-search", "healthy", true),
            md("trusty-mpm", "unknown", true),
        ]);
        assert_eq!(r.verdict, "undetermined");
        assert_eq!(r.exit_code(), 4);

        let worse = DoctorReport::build(vec![
            md("trusty-search", "down", true),
            md("trusty-mpm", "unknown", true),
        ]);
        assert_eq!(worse.verdict, "degraded");
        assert_eq!(worse.exit_code(), 2);
    }

    fn broker(health: &'static str) -> BrokerDoctor {
        BrokerDoctor {
            member: "trusty-browser".to_owned(),
            version: Some("0.13.0".to_owned()),
            socket: None,
            health,
        }
    }

    /// Why (#13675): a broker that is absent, unconfigured or on a platform
    /// with no broker service must not move the verdict; a configured,
    /// unreachable one follows the member rule and degrades it.
    /// What: over an `ok` report, `not_installed`, `not_configured`, `n/a` and
    /// `healthy` stay `ok`/exit 0; `unknown` is `undetermined`/exit 4; `down`
    /// is `degraded`/exit 2 and outranks an undetermined member. The broker
    /// never joins `members`, and `brokers` serialises only when non-empty.
    /// Test: This is the test.
    #[test]
    fn broker_rows_fold_into_the_verdict() {
        use crate::commands::stack::broker::{NOT_APPLICABLE, NOT_CONFIGURED};
        let ok = || DoctorReport::build(vec![md("trusty-search", "healthy", true)]);
        for quiet in [
            health_str::NOT_INSTALLED,
            NOT_CONFIGURED,
            NOT_APPLICABLE,
            health_str::HEALTHY,
        ] {
            let r = ok().with_brokers(vec![broker(quiet)]);
            assert_eq!((r.verdict, r.exit_code()), ("ok", 0), "{quiet}");
        }
        let unknown = ok().with_brokers(vec![broker(health_str::UNKNOWN)]);
        assert_eq!((unknown.verdict, unknown.exit_code()), ("undetermined", 4));
        let down = DoctorReport::build(vec![md("trusty-mpm", "unknown", true)])
            .with_brokers(vec![broker(health_str::DOWN)]);
        assert_eq!((down.verdict, down.exit_code()), ("degraded", 2));

        let v = serde_json::to_value(ok().with_brokers(vec![broker(health_str::DOWN)]))
            .expect("serialises");
        assert_eq!(v["members"].as_array().map(Vec::len), Some(1));
        assert_eq!(v["brokers"][0]["member"], "trusty-browser");
        assert_eq!(v["brokers"][0]["health"], "down");
        assert!(serde_json::to_value(ok()).expect("serialises")["brokers"].is_null());
    }
}
