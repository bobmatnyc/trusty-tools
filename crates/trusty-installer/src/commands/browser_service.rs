//! Restart the `com.trusty.browser` broker after tctl places a new
//! trusty-browser (#13675, owner ruling "Restart on change").
//!
//! Why: launchd keeps the broker process it started. A replaced binary on disk
//! serves nothing until the job restarts, so an install or upgrade that placed
//! a new trusty-browser left the old broker running. `trusty-browser
//! install-service` rewrites the plist and `kickstart -k`s a loaded job
//! (`crates/trusty-browser/src/launchd.rs`, `manage_with`).
//! What: [`plan`] decides from [`Facts`] alone; [`restart`] runs the decision
//! through an injected runner and returns a [`Step`]. `tctl install` and `tctl
//! upgrade` call [`restart_broker`] only inside
//! `InstallSigner::sign_then_start_attested`, so the broker never restarts on
//! a binary whose sign step failed.
//! Test: `browser_service_tests.rs`, and
//! `macos_signing::install_step::tests::every_service_start_goes_through_the_sign_gate`.

use std::path::Path;

/// The stable-set member whose broker this step restarts.
pub const MEMBER: &str = super::stack::broker::BROWSER_MEMBER;

/// The launchd label `trusty-browser install-service` owns.
pub const LABEL: &str = "com.trusty.browser";

/// The arguments tctl passes to `trusty-browser`.
///
/// Why `--no-sign`: `install-service` refuses a binary that fails its own
/// requirement (identifier `com.trusty.browser`, team `4JH68XUHC5`) unless it
/// can sign with that team's identity. tctl runs it only after its own sign
/// step attested a Developer ID signature with that identifier on both
/// binaries, so the child's check adds nothing on a team host and refuses a
/// working binary on any other host.
pub const INSTALL_SERVICE_ARGS: [&str; 2] = ["install-service", "--no-sign"];

/// The stderr line `--no-sign` prints; it is false for a binary tctl signed.
const NO_SIGN_WARNING_PREFIX: &str = "warning: --no-sign:";

/// What [`plan`] decides from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Facts {
    /// The host is macOS, the one platform with a broker service.
    pub macos: bool,
    /// This run placed a build other than the one installed before it.
    pub placed_new: bool,
    /// `~/Library/LaunchAgents/com.trusty.browser.plist` exists.
    pub plist: bool,
    /// tctl's sign step attested both browser binaries Developer-ID signed.
    pub attested: bool,
}

/// What the step does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Plan {
    /// No command and no line: off macOS, or no new binary was placed.
    Skip,
    /// The service was never installed: one next-step line, no command.
    Hint,
    /// The new binary carries no attested signature: warn, run nothing.
    Unsigned,
    /// Run `trusty-browser install-service --no-sign`.
    Run,
}

/// Decide the step from `f`.
///
/// What: off macOS is `Skip`; no plist is `Hint`, placed or not; an unchanged
/// binary is `Skip`; an unattested new one is `Unsigned`; otherwise `Run`.
/// Test: `plan_runs_only_for_a_new_attested_binary_with_a_plist`.
pub fn plan(f: Facts) -> Plan {
    if !f.macos {
        return Plan::Skip;
    }
    if !f.plist {
        return Plan::Hint;
    }
    if !f.placed_new {
        return Plan::Skip;
    }
    if !f.attested {
        return Plan::Unsigned;
    }
    Plan::Run
}

/// The step's result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    /// `false` when the broker should run the new binary and does not.
    pub ok: bool,
    /// The line to print, with no level prefix; empty prints nothing.
    pub line: String,
}

impl Step {
    /// Nothing done, nothing to say.
    pub fn quiet() -> Self {
        Self {
            ok: true,
            line: String::new(),
        }
    }
}

/// Run [`plan`]`(facts)` for the binary at `exe`.
///
/// Why: the decision and the report are the contract; the child process is
/// injected so a test can stand in a failing `install-service`.
/// What: `Run` calls `run(exe, INSTALL_SERVICE_ARGS)`. `Ok` is a clean
/// restart line. `Err` and `Unsigned` are `ok: false` with a line that says
/// the broker was NOT restarted and names the next-step command.
/// Test: `a_new_binary_restarts_the_broker`, `an_unchanged_binary_runs_nothing`,
/// `no_plist_prints_the_next_step_and_runs_nothing`,
/// `a_failed_install_service_is_never_reported_clean`,
/// `an_unsigned_new_binary_is_not_registered`, `off_macos_runs_nothing`.
pub fn restart(
    exe: &Path,
    facts: Facts,
    run: impl FnOnce(&Path, &[&str]) -> Result<(), String>,
) -> Step {
    let exe_s = exe.display();
    let not_restarted = |why: String, next: String| Step {
        ok: false,
        line: format!(
            "{MEMBER}: the {LABEL} broker was NOT restarted and still runs the previous \
             binary: {why}; next: run `{next}`"
        ),
    };
    match plan(facts) {
        Plan::Skip => Step::quiet(),
        Plan::Hint => Step {
            ok: true,
            line: format!(
                "{MEMBER}: the {LABEL} broker is not installed; to run it, run \
                 `{exe_s} install-service`"
            ),
        },
        Plan::Unsigned => not_restarted(
            "tctl attested no Developer ID signature on the new binary".to_owned(),
            format!("{exe_s} install-service"),
        ),
        Plan::Run => {
            let command = format!("{exe_s} {}", INSTALL_SERVICE_ARGS.join(" "));
            match run(exe, &INSTALL_SERVICE_ARGS) {
                Ok(()) => Step {
                    ok: true,
                    line: format!("{MEMBER}: restarted the {LABEL} broker on the new binary"),
                },
                Err(why) => not_restarted(format!("`{command}` failed: {why}"), command),
            }
        }
    }
}

/// The live step: real facts and the real `install-service`.
///
/// What: [`restart`] with `macos` from the build target, `plist` from
/// `plist_path_for(MEMBER)`, and [`run_install_service`].
/// Test: the parts are tested; this composition runs `launchctl` through the
/// child, so no unit test calls it.
pub fn restart_broker(exe: &Path, placed_new: bool, attested: bool) -> Step {
    let facts = Facts {
        macos: cfg!(target_os = "macos"),
        placed_new,
        plist: super::plist_label::plist_path_for(MEMBER).is_some_and(|p| p.exists()),
        attested,
    };
    restart(exe, facts, run_install_service)
}

/// Run `exe args`, capturing its output so it never reaches the terminal.
///
/// What: `Ok` on exit 0. Otherwise `Err` names the exit status and the
/// child's stderr lines, minus the `--no-sign` warning.
/// Test: `run_install_service_drops_the_no_sign_warning_from_the_cause`,
/// `run_install_service_is_ok_on_exit_zero`.
pub fn run_install_service(exe: &Path, args: &[&str]) -> Result<(), String> {
    let out = std::process::Command::new(exe)
        .args(args)
        .output()
        .map_err(|e| format!("could not run it: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let cause: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with(NO_SIGN_WARNING_PREFIX))
        .collect();
    if cause.is_empty() {
        Err(format!("exited with {}", out.status))
    } else {
        Err(format!("exited with {}: {}", out.status, cause.join("; ")))
    }
}

#[cfg(test)]
#[path = "browser_service_tests.rs"]
mod tests;
