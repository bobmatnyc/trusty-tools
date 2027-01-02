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
//! a binary whose sign step failed. #13675 (owner ruling "Restart with
//! --no-sign"): a host with no Developer ID identity restarts it too.
//! #14979: [`converge`] gives the step to `trusty-browser setup` where the
//! release has it: only `setup` can tell an old broker beside a new binary, and
//! it restarts no current one. [`restart`] stays the way for older releases.
//! Test: `browser_service_tests.rs`, and
//! `macos_signing::install_step::tests::every_service_start_goes_through_the_sign_gate`.

use std::path::Path;

use super::browser_setup::{self, BrokerRun, Support};
pub use super::macos_signing::install_step::Attestation;

/// The stable-set member whose broker this step restarts.
pub const MEMBER: &str = super::stack::broker::BROWSER_MEMBER;

/// The launchd label `trusty-browser install-service` owns.
// #13675: from the registry, never a literal (#4919 drift scan).
pub const LABEL: &str = trusty_common::launchd_labels::BROWSER;

/// The arguments tctl passes to `trusty-browser`.
///
/// Why `--no-sign`: `install-service` refuses a binary that fails its own
/// requirement (identifier `com.trusty.browser`, team `4JH68XUHC5`) unless it
/// can sign with that team's identity. tctl runs it only after its own sign
/// step attested a Developer ID signature with that identifier on both
/// binaries, so the child's check adds nothing on a team host and refuses a
/// working binary on any other host. #13675: on a host with no identity at
/// all, `--no-sign` is the only form that registers the broker.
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
    /// How tctl's sign step left both browser binaries (#13675).
    pub signing: Attestation,
}

/// What the step does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Plan {
    /// No command and no line: off macOS, or no new binary was placed.
    Skip,
    /// The service was never installed: one next-step line, no command.
    Hint,
    /// The new binaries are partly attested: warn, run nothing.
    Unsigned,
    /// Run `trusty-browser install-service --no-sign`.
    Run,
}

/// Decide the step from `f`.
///
/// What: off macOS is `Skip`; no plist is `Hint`, placed or not; an unchanged
/// binary is `Skip`; a new one is `Run` when attested or (#13675) when the
/// host has no identity, and `Unsigned` when partly attested.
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
    match f.signing {
        // #13675: "Restart with --no-sign" — no identity runs it too.
        Attestation::Attested | Attestation::NoIdentity => Plan::Run,
        Attestation::Partial { .. } => Plan::Unsigned,
    }
}

/// The `install-service` command that works on this host (#13675).
///
/// What: `<exe> install-service --no-sign` when the host has no Developer ID
/// identity and the binaries are not attested (plain `install-service`
/// refuses there); `<exe> install-service` otherwise.
/// Test: `no_plist_prints_the_next_step_and_runs_nothing`,
/// `a_partly_attested_new_binary_is_not_registered`.
fn next_step(exe: &Path, signing: Attestation) -> String {
    let no_sign = matches!(
        signing,
        Attestation::NoIdentity
            | Attestation::Partial {
                host_identity: false
            }
    );
    let flag = if no_sign { " --no-sign" } else { "" };
    format!("{} install-service{flag}", exe.display())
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
/// the broker was NOT restarted and names the next-step command; every
/// printed command is one that works on this host (#13675).
/// Test: `a_new_binary_restarts_the_broker`, `an_unchanged_binary_runs_nothing`,
/// `no_plist_prints_the_next_step_and_runs_nothing`,
/// `a_failed_install_service_is_never_reported_clean`,
/// `a_no_identity_host_restarts_the_broker_with_no_sign`,
/// `a_partly_attested_new_binary_is_not_registered`, `off_macos_runs_nothing`.
pub fn restart(
    exe: &Path,
    facts: Facts,
    run: impl FnOnce(&Path, &[&str]) -> Result<(), String>,
) -> Step {
    let next = next_step(exe, facts.signing);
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
            // #13675: the command must work here, `--no-sign` with no identity.
            line: format!("{MEMBER}: the {LABEL} broker is not installed; to run it, run `{next}`"),
        },
        Plan::Unsigned => not_restarted(
            "tctl attested a Developer ID signature on only part of the new binaries".to_owned(),
            next,
        ),
        Plan::Run => {
            let command = format!("{} {}", exe.display(), INSTALL_SERVICE_ARGS.join(" "));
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

/// The run that asks for the broker step (#14979).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Caller {
    /// `tctl install` of a set nobody named the browser in.
    BareInstall,
    /// `tctl install trusty-browser`: the person asked for the browser.
    NamedInstall,
    /// `tctl upgrade`.
    Upgrade,
}

/// A runner of `trusty-browser` with arguments; `Err` holds the cause.
pub type RunBrowser<'a> = dyn Fn(&Path, &[&str]) -> Result<(), String> + 'a;

/// The programs [`converge`] may run; a test stands in for each.
pub struct Programs<'a> {
    /// [`browser_setup::support`].
    pub support: &'a dyn Fn(&Path) -> Support,
    /// [`browser_setup::broker_step`].
    pub setup: &'a dyn Fn(&Path) -> Result<BrokerRun, String>,
    /// [`run_install_service`].
    pub install_service: &'a RunBrowser<'a>,
}

/// Bring the broker to the installed program (#14979).
///
/// Why: a run that stopped between the new binary and the restart left the old
/// broker running, and the next run saw an unchanged version and did nothing.
/// What: nothing off macOS. Without a plist only a named install registers the
/// service. Partly attested binaries register nothing. A release with `setup`
/// gets [`browser_setup::broker_step`], new binary or not. An older release
/// gets `install-service` for a new binary or a new registration only, because
/// that verb restarts without a look; an unchanged one is reported as not
/// checked. A release that gave no clear answer gets the same, and the cause
/// is always in the line. A refusal of `setup` keeps its own next action, so tctl
/// never points back into the same refusal. `ok: false` whenever the broker is not shown to run.
/// Test: `a_new_binary_beside_an_old_broker_is_repaired_14979`,
/// `a_current_broker_is_not_restarted_14979`,
/// `only_a_named_install_registers_the_service_14979`,
/// `an_older_release_uses_install_service_14979`,
/// `an_unclear_release_is_reported_14979`,
/// `a_foreign_job_is_named_and_left_alone_14979`,
/// `partly_signed_binaries_register_nothing_14979`.
pub fn converge(exe: &Path, facts: Facts, caller: Caller, run: &Programs<'_>) -> Step {
    if !facts.macos {
        return Step::quiet();
    }
    if !facts.plist && caller != Caller::NamedInstall {
        return match caller {
            // The install ends with the one command that connects Chrome.
            Caller::BareInstall => Step::quiet(),
            _ => restart(exe, facts, run.install_service),
        };
    }
    let needed = facts.placed_new || !facts.plist;
    let step = |ok: bool, text: String| Step {
        ok,
        line: format!("{MEMBER}: the {LABEL} broker {text}"),
    };
    let restart_line = next_step(exe, facts.signing);
    let unchecked = |why: &str| {
        step(
            true,
            format!(
                "was not checked: {why}; if it still runs an older version, run `{restart_line}`"
            ),
        )
    };
    if matches!(facts.signing, Attestation::Partial { .. }) {
        return match (facts.plist, needed) {
            (true, true) => restart(exe, facts, run.install_service),
            (true, false) => unchecked("only part of the browser binaries is signed"),
            (false, _) => step(
                false,
                format!(
                    "was NOT started: only part of the browser binaries is signed; next: run \
                     `{restart_line}`"
                ),
            ),
        };
    }
    let by_install_service = || {
        if facts.plist {
            return restart(exe, facts, run.install_service);
        }
        let command = format!("{} {}", exe.display(), INSTALL_SERVICE_ARGS.join(" "));
        match (run.install_service)(exe, &INSTALL_SERVICE_ARGS) {
            Ok(()) => step(true, "was registered and started".to_owned()),
            Err(why) => step(
                false,
                format!("was NOT started: `{command}` failed: {why}; next: run `{command}`"),
            ),
        }
    };
    match (run.support)(exe) {
        Support::Yes => match (run.setup)(exe) {
            Ok(BrokerRun::Current) if !needed => Step::quiet(),
            Ok(BrokerRun::Current) => step(true, "already runs the installed version".to_owned()),
            Ok(BrokerRun::Started) => step(true, "now runs the installed version".to_owned()),
            // #14979: `setup` ends its own refusal with the next action; only a run
            // that said nothing needs one, and `install-service` always restarts.
            Err(why) => {
                let next = if why.contains(browser_setup::REFUSED) {
                    String::new()
                } else {
                    format!("; next: run `{restart_line}`")
                };
                step(
                    false,
                    format!("is NOT shown to run the installed version: {why}{next}"),
                )
            }
        },
        Support::No if needed => by_install_service(),
        Support::No => unchecked("this release has no `setup` that could tell"),
        Support::Unknown(why) if needed => {
            let done = by_install_service();
            Step {
                line: format!("{}; {why}", done.line),
                ..done
            }
        }
        Support::Unknown(why) => step(
            false,
            format!("could not be checked: {why}; next: run `{restart_line}`"),
        ),
    }
}

/// The live step: real facts and the real programs.
///
/// What: [`converge`] with `macos` from the build target, `plist` from
/// `plist_path_for(MEMBER)`, and the sign gate's `signing`.
/// Test: the parts are tested; this composition runs `launchctl` through the
/// child, so no unit test calls it.
pub fn restart_broker(exe: &Path, placed_new: bool, signing: Attestation, caller: Caller) -> Step {
    let facts = Facts {
        macos: cfg!(target_os = "macos"),
        placed_new,
        plist: super::plist_label::plist_path_for(MEMBER).is_some_and(|p| p.exists()),
        signing,
    };
    let run = Programs {
        support: &|exe| browser_setup::support(exe, &super::content_step::ProcessRunner::probe()),
        setup: &|exe| browser_setup::broker_step(exe, browser_setup::BROKER_DEADLINE),
        install_service: &run_install_service,
    };
    converge(exe, facts, caller, &run)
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
