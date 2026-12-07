//! Unit tests for the `issue_audit_recent` doctor fold (#7097).

use super::*;
use crate::core::issue_audit::{AuditRow, Verdict};

/// An audit whose every row passed.
fn clean(number: u64) -> IssueAudit {
    IssueAudit {
        number,
        rows: vec![
            AuditRow {
                requirement: "project",
                verdict: Verdict::Pass,
                detail: "trusty-mpm".to_string(),
            },
            AuditRow {
                requirement: "milestone",
                verdict: Verdict::Pass,
                detail: "Backlog · mpm/core".to_string(),
            },
        ],
    }
}

/// An audit failing one named requirement.
fn broken(number: u64, requirement: &'static str) -> IssueAudit {
    IssueAudit {
        number,
        rows: vec![AuditRow {
            requirement,
            verdict: Verdict::Fail,
            detail: "absent".to_string(),
        }],
    }
}

#[test]
fn issue_audit_clean_sweep_is_ok() {
    let check = build_issue_audit_check(Ok(vec![clean(7093), clean(7092)]));
    assert_eq!(check.status, CheckStatus::Ok);
    assert!(check.message.contains('2'), "{}", check.message);
}

#[test]
fn issue_audit_empty_window_is_ok() {
    // A week with no new issues is a clean week, not an unknown one.
    let check = build_issue_audit_check(Ok(Vec::new()));
    assert_eq!(check.status, CheckStatus::Ok);
}

#[test]
fn issue_audit_violations_warn_with_the_numbers() {
    let check = build_issue_audit_check(Ok(vec![
        clean(7093),
        broken(7104, "component label"),
        broken(7103, "milestone"),
    ]));
    assert_eq!(check.status, CheckStatus::Warn);
    assert!(check.message.contains("#7104"), "{}", check.message);
    assert!(check.message.contains("#7103"), "{}", check.message);
    assert!(
        check.message.contains("component label"),
        "the warning names which requirement each issue missed: {}",
        check.message
    );
    assert!(
        !check.message.contains("#7093"),
        "a passing issue is not listed as a violation: {}",
        check.message
    );
}

/// The warning's remediation names the attach that works (#7952).
///
/// Why: `gh issue edit <N> --add-project "<title>"` exits 0 without attaching
/// when the title does not resolve in the scope gh derives from the repository,
/// so a doctor row that offers it sends the operator back to the same no-op.
/// What: the `Warn` message carries the owner-scoped, number-keyed form only.
#[test]
fn issue_audit_warning_names_the_owner_scoped_attach() {
    let check = build_issue_audit_check(Ok(vec![broken(7945, "project")]));
    assert_eq!(check.status, CheckStatus::Warn);
    assert!(
        check.message.contains("gh project item-add"),
        "{}",
        check.message
    );
    assert!(
        !check.message.contains("--add-project"),
        "the silent form must not be offered: {}",
        check.message
    );
}

#[test]
fn issue_audit_gh_failure_is_not_a_pass() {
    // #7097, the Fail-Open Check: an audit that could not run must never report
    // clean. Absent gh and unauthenticated gh both arrive here as an Err.
    for reason in [
        "`gh` is not installed or not on PATH.",
        "`gh issue list` failed (exit 4): gh auth login required",
    ] {
        let check = build_issue_audit_check(Err(reason.to_string()));
        assert_eq!(
            check.status,
            CheckStatus::Unknown,
            "a gh failure must be UNDETERMINED, not Ok: {reason}"
        );
        assert_ne!(check.status, CheckStatus::Ok);
        assert!(
            check.message.contains(reason),
            "the reason is quoted: {}",
            check.message
        );
        assert!(
            check.message.contains("not clean"),
            "the message must not read as a pass: {}",
            check.message
        );
    }
}

#[test]
fn issue_audit_caps_the_named_failures() {
    // A busy week leaves dozens of violations; naming all of them scrolls the
    // rest of `tm doctor` away.
    let audits: Vec<IssueAudit> = (0..NAMED_LIMIT + 5)
        .map(|i| broken(7000 + i as u64, "component label"))
        .collect();
    let check = build_issue_audit_check(Ok(audits));
    assert_eq!(check.status, CheckStatus::Warn);
    assert_eq!(
        check.message.matches('#').count(),
        NAMED_LIMIT,
        "only the first {NAMED_LIMIT} are named: {}",
        check.message
    );
    assert!(check.message.contains("and 5 more"), "{}", check.message);
    assert!(
        check
            .message
            .starts_with(&format!("{} of {}", NAMED_LIMIT + 5, NAMED_LIMIT + 5)),
        "the counts stay exact: {}",
        check.message
    );
}

#[test]
fn issue_audit_check_never_fails() {
    // Ticket hygiene must not turn `tm doctor` red — a red doctor is a signal
    // an operator drops everything for, and a missing milestone is not that.
    let probes = [
        Ok(vec![clean(1)]),
        Ok(vec![broken(2, "project")]),
        Ok(Vec::new()),
        Err("boom".to_string()),
    ];
    for probe in probes {
        let check = build_issue_audit_check(probe);
        assert_ne!(
            check.status,
            CheckStatus::Fail,
            "the check is advisory: {}",
            check.message
        );
        assert_eq!(check.name, CHECK_NAME);
    }
}

/// #12445: the `gh` bound leaves room for the config reads under the row's.
#[test]
fn the_gh_budget_fits_inside_the_row_budget() {
    assert!(
        AUDIT_GH_BUDGET < crate::core::doctor_bounded::ROW_BUDGET,
        "{AUDIT_GH_BUDGET:?}"
    );
}

/// Kills the stub `gh` on drop, so a red run leaves no sleeper behind and
/// does not hold the runtime's blocking pool at shutdown.
struct KillOnDrop(Option<libc::pid_t>);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if let Some(pid) = self.0 {
            // SAFETY: `kill` takes no pointers; a stale pid only yields ESRCH.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }
}

/// Whether `pid` still names a process (a reaped child does not).
fn pid_alive(pid: libc::pid_t) -> bool {
    // SAFETY: signal 0 only checks that the pid exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

/// The pid the stub `gh` wrote to `pid_file`, polled until `deadline`.
///
/// `None` when no complete pid appeared in time; the caller fails on that.
fn wait_for_pid(pid_file: &std::path::Path, deadline: Duration) -> Option<libc::pid_t> {
    let end = std::time::Instant::now() + deadline;
    loop {
        let pid = std::fs::read_to_string(pid_file)
            .ok()
            .and_then(|s| s.trim().parse().ok());
        if pid.is_some() || std::time::Instant::now() >= end {
            return pid;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// #12445: a `gh` that hangs is killed at the row's own `gh` bound, and the
/// row reads Unknown — never Ok — with no `gh` child left running.
#[tokio::test(flavor = "multi_thread")]
async fn a_hung_gh_is_killed_before_the_row_budget() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pid_file = dir.path().join("gh.pid");
    let script = format!(
        "#!/bin/sh\necho $$ > '{}'\nexec sleep 30\n",
        pid_file.display()
    );
    trusty_common::exec_stub::write_executable(&dir.path().join("gh"), script)
        .expect("write stub gh");
    let gh_env = GhEnv::from_identity_vars(vec![(
        crate::core::gh_session_shim::GH_SHIM_ENV.to_string(),
        dir.path().to_string_lossy().into_owned(),
    )]);

    // The `gh` budget leaves room for a fresh stub's first exec on macOS,
    // which can take longer than 500 ms; it stays below the row bound.
    let gh_budget = Duration::from_secs(2);
    let row_bound = Duration::from_secs(5);
    let row = crate::core::doctor_bounded::row_within(
        CHECK_NAME,
        row_bound,
        check_issue_audit_recent_with(None, gh_env, gh_budget),
    )
    .await;
    let pid = wait_for_pid(&pid_file, Duration::from_secs(5));
    let _guard = KillOnDrop(pid);

    assert_eq!(row.name, CHECK_NAME);
    assert_eq!(row.status, CheckStatus::Unknown, "{}", row.message);
    let pid = pid.unwrap_or_else(|| {
        panic!(
            "the stub gh never wrote {} within the deadline, so the test cannot tell \
             whether it was killed: {}",
            pid_file.display(),
            row.message
        )
    });
    assert!(
        !pid_alive(pid),
        "the stub gh (pid {pid}) is still running after the row returned: {}",
        row.message
    );
}
