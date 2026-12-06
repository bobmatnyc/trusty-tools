//! `tctl start`, `tctl stop`, `tctl restart` — daemon lifecycle commands.
//!
//! Why: Lifecycle commands bring daemons up, take them down, or bounce them
//! connection-safely (SIGTERM drain, #534). They are system-scope and require a
//! blast-radius confirmation unless `--yes` is set. Crucially, not every member
//! is launchd-managed: the shared daemons (search/memory/analyze/review/console)
//! register launchd agents and are controlled via `launchctl bootstrap`/`bootout`,
//! while trusty-mpm is process-managed and controlled via its own
//! `trusty-mpm start|stop|restart` subcommands (#1332 decision 3). Encoding the
//! per-member [`ManageStrategy`](super::stable_set::ManageStrategy) lets one
//! handler drive both correctly.
//!
//! What: resolves members via `stable_set::select_members`, filters to daemons,
//! drops the members not installed on this host (#10975), confirms the blast
//! radius (mirroring `install::run`), then applies the verb in
//! topological order (start = forward, stop = reverse, restart = bootout, wait
//! for launchd to finish the unload, then bootstrap per member). launchd members
//! use the shared `trusty_common::launchd::LaunchdConfig` `bootout`/`bootstrap`
//! (macOS-only), and restart routes through `restart_gracefully` so the two are
//! never issued back to back (#6618); `OwnVerb` members shell out to their own
//! subcommand.
//!
//! #11086: on Linux, `restart` runs each member's own `<install dir>/<binary>
//! restart` and then compares the running version with the installed one; see
//! [`restart_on_linux`] and the `lifecycle_linux` child module.
//!
//! Test: `lifecycle_tests.rs` covers ordering, the report shaping/exit code, the
//! `Action` verb-name mapping, and (#10975) the not-installed filter driven
//! through a `ServiceEnv` fake; the actual launchctl/subprocess calls are
//! side-effecting and never invoked in tests. `lifecycle_linux_tests.rs` drives
//! the Linux restart (#11086) against stub binaries in a temp install dir.

use std::path::Path;

use serde::Serialize;

use super::service_bootstrap::{RealServiceEnv, ServiceEnv};
use super::stable_set::{select_members, ManageStrategy, StableMember};
use crate::output::render_json;
use linux::RestartHost;

#[path = "lifecycle_linux.rs"]
mod linux;

/// The manual-lifecycle note for a launchd member on a host without launchd.
///
/// Why (#11086): `tctl start|stop|restart` printed "only supported on macOS"
/// where `tctl upgrade` printed what the operator has to do; one text serves
/// both.
/// What: `"<verb> the <binary> daemon manually (launchd is macOS-only)"`.
/// Test: `linux_lifecycle_output_never_says_macos_only`,
/// `super::upgrade::tests::restart_plan_launchd_member_off_macos_is_manual`.
pub(super) fn manual_lifecycle_note(verb: &str, binary: &str) -> String {
    format!("{verb} the {binary} daemon manually (launchd is macOS-only)")
}

/// #10975: the outcome detail for a member a bare verb skips because it is not
/// on this host. Info, not a failure: the outcome is `ok`.
const NOT_INSTALLED_NOTE: &str = "skipped (not installed)";

/// The lifecycle verb being applied.
///
/// Why: start/stop/restart share the same orchestration (resolve → confirm →
/// per-member apply) but differ in ordering and the underlying action; encoding
/// the verb as an enum keeps one code path with three small branch points.
/// What: `Start` (forward order, bring up), `Stop` (reverse order, take down),
/// `Restart` (bootout, wait for the unload, then bootstrap per member — #6618).
/// Test: `tests::ordering_is_directional`, `tests::verb_name`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verb {
    /// Bring daemons up (forward topological order).
    Start,
    /// Take daemons down (reverse topological order).
    Stop,
    /// Bounce daemons (stop then start each).
    Restart,
}

impl Verb {
    /// The lower-case command name for labels and member subcommands.
    ///
    /// Why: used both in the human/JSON report and as the `<binary> <verb>`
    /// subcommand for process-managed members; one source avoids drift.
    /// What: `"start"` / `"stop"` / `"restart"`.
    /// Test: `tests::verb_name`.
    fn name(self) -> &'static str {
        match self {
            Verb::Start => "start",
            Verb::Stop => "stop",
            Verb::Restart => "restart",
        }
    }
}

/// One member's lifecycle outcome for the report.
///
/// Why: a typed per-member result keeps the `--json` output stable + testable.
/// What: `member` crate name; `ok` whether the action succeeded; `detail` a
/// human note (action taken or the error).
/// Test: `tests::report_serialises`.
#[derive(Clone, Debug, Serialize)]
pub struct LifecycleOutcome {
    /// Crate name acted upon.
    pub member: String,
    /// Whether the lifecycle action succeeded.
    pub ok: bool,
    /// Human detail / error message.
    pub detail: String,
}

/// The aggregate lifecycle report.
///
/// Why: `--json` consumers want the rollup + verdict in one object.
/// What: holds the verb, per-member outcomes, and the computed `all_ok`.
/// Test: `tests::report_serialises`, `tests::exit_code_reflects_all_ok`.
#[derive(Clone, Debug, Serialize)]
pub struct LifecycleReport {
    /// The verb applied (`start`/`stop`/`restart`).
    pub verb: Verb,
    /// Per-member outcomes in application order.
    pub members: Vec<LifecycleOutcome>,
    /// Whether every member's action succeeded.
    pub all_ok: bool,
}

impl LifecycleReport {
    /// Build a report and derive `all_ok`.
    ///
    /// Why: one place derives the verdict so JSON + exit code agree.
    /// What: `all_ok = every outcome ok` (vacuously true on an empty set).
    /// Test: `tests::exit_code_reflects_all_ok`.
    fn build(verb: Verb, members: Vec<LifecycleOutcome>) -> Self {
        let all_ok = members.iter().all(|m| m.ok);
        Self {
            verb,
            members,
            all_ok,
        }
    }

    /// Process exit code: 0 all ok, 2 any failed.
    ///
    /// Why: automation branches on this.
    /// What: `0` if `all_ok`, else `2`.
    /// Test: `tests::exit_code_reflects_all_ok`.
    fn exit_code(&self) -> i32 {
        if self.all_ok {
            0
        } else {
            2
        }
    }
}

/// Order the daemon members for a verb (start forward, stop/restart reverse).
///
/// Why: dependencies must come up before dependents and go down after them;
/// `start` walks the topological (stable-set) order, `stop`/`restart` walk it in
/// reverse so dependents stop first.
///
/// Note on `restart`: restart is a PER-MEMBER ROLLING bounce — each member is
/// stopped-then-started in turn (`apply_to_member` does bootout+bootstrap for one
/// member before moving to the next). It is NOT a stop-all-then-start-all barrier.
/// The reversed iteration order here is purely about teardown grouping (so a
/// dependent is bounced before the dependency it relies on); it does not imply
/// the whole stack goes down before any member comes back up.
///
/// What: filters `selected` to daemons (non-`None` strategy) and reverses for
/// `Stop`/`Restart`.
/// Test: `tests::ordering_is_directional`.
fn order_for(verb: Verb, selected: &[StableMember]) -> Vec<StableMember> {
    let mut daemons: Vec<StableMember> = selected
        .iter()
        .filter(|m| m.manage != ManageStrategy::None)
        .cloned()
        .collect();
    if verb != Verb::Start {
        daemons.reverse();
    }
    daemons
}

/// Handle `tctl start [<members>…]`.
///
/// Why: Phase-2 entry point — bring the selected daemons up.
/// What: forwards to [`run_lifecycle`] with [`Verb::Start`].
/// Test: side-effecting; the pure pieces are tested via `order_for`/`LifecycleReport`.
pub fn run_start(members: &[String], yes: bool, json: bool) -> i32 {
    run_lifecycle(Verb::Start, members, yes, json)
}

/// Handle `tctl stop [<members>…]`.
///
/// Why: Phase-2 entry point — take the selected daemons down (graceful SIGTERM).
/// What: forwards to [`run_lifecycle`] with [`Verb::Stop`].
/// Test: side-effecting; see `run_start`.
pub fn run_stop(members: &[String], yes: bool, json: bool) -> i32 {
    run_lifecycle(Verb::Stop, members, yes, json)
}

/// Handle `tctl restart [<members>…]`.
///
/// Why: Phase-2 entry point — bounce the selected daemons connection-safely.
/// What: forwards to [`run_lifecycle`] with [`Verb::Restart`].
/// Test: side-effecting; see `run_start`.
pub fn run_restart(members: &[String], yes: bool, json: bool) -> i32 {
    run_lifecycle(Verb::Restart, members, yes, json)
}

/// Shared orchestration for all three lifecycle verbs, on the real host.
///
/// Why: the three verbs share resolve → confirm → ordered-apply; one helper
/// avoids triplication (DRY).
/// What: [`run_lifecycle_on`] over [`RealServiceEnv`] and the real restart host.
/// Test: `tests::bare_verbs_skip_members_that_are_not_installed` drives the
/// shared body through a fake.
fn run_lifecycle(verb: Verb, members: &[String], yes: bool, json: bool) -> i32 {
    run_lifecycle_on(
        &RealServiceEnv,
        &linux::RealRestartHost,
        verb,
        members,
        yes,
        json,
    )
    .0
}

/// Is any trace of `binary` on this host — the binary, its plist, or its
/// loaded launchd label (#10975)?
///
/// Why: the stable set lists members this host may never have installed (an
/// internal trusty-events, an uninstalled trusty-search). Acting on one ran
/// `launchctl` for a unit that does not exist. Plist presence alone is the
/// wrong test: a binary without its plist still needs `start` to install the
/// service (#2556), and a loaded label whose plist is gone must reach
/// [`launchd_preflight`] so it errors instead of being skipped.
/// What: `Ok(true)` when any of the three [`ServiceEnv`] signals holds. A plist
/// or launchd probe that could not run is `Err` naming it, never "absent".
/// Test: `tests::presence_reads_all_three_signals`,
/// `tests::failed_presence_probe_is_an_error_not_a_skip`.
fn member_installed(env: &dyn ServiceEnv, binary: &str) -> Result<bool, String> {
    if env.binary_resolves(binary) {
        return Ok(true);
    }
    Ok(env.probe_plist(binary)? || env.probe_loaded(binary)?)
}

/// The outcome for a member whose presence probe failed (#10975 review): a
/// failure naming the probe, never the ok not-installed skip.
fn probe_failed(verb: Verb, m: &StableMember, err: &str) -> LifecycleOutcome {
    let detail = format!("cannot tell whether it is installed: {err}");
    eprintln!("tctl {}: {}: {detail}", verb.name(), m.crate_name);
    LifecycleOutcome {
        member: m.crate_name.clone(),
        ok: false,
        detail,
    }
}

/// Shared orchestration for all three lifecycle verbs, over a [`ServiceEnv`]
/// and a [`RestartHost`].
///
/// Why: the presence filter (#10975) reads the host, so a test needs to inject
/// a fake host to drive the whole verb path without touching launchd. #11086:
/// the Linux restart reads the install dir and the health probe, so those are
/// injected too.
/// What: resolves members (unknown → exit 3), orders them per verb, then splits
/// off the members [`member_installed`] says are absent. A NAMED absent member
/// exits 2 with `<name>: not installed` before any action; with no member named,
/// each absent one gets an ok [`NOT_INSTALLED_NOTE`] outcome and is left out of
/// the prompt. A member whose presence probe failed gets a failed outcome and
/// no action. Confirms the blast radius unless `--yes`/non-interactive/`--json`,
/// applies the verb to each present member via [`apply_to_member`] (on Linux,
/// `restart` goes through [`restart_on_linux`] instead, #11086), then renders
/// the report. Returns the exit code and the outcomes (empty on an early exit).
/// Test: `tests::bare_verbs_skip_members_that_are_not_installed`,
/// `tests::bare_verb_acts_on_present_and_skips_absent_members`,
/// `tests::named_member_not_installed_exits_2_with_no_action`,
/// `tests::start_installs_a_member_whose_plist_is_absent`,
/// `tests::loaded_label_without_plist_errors_before_bootout`,
/// `tests::failed_presence_probe_is_an_error_not_a_skip`,
/// `rejected_restart_is_failed_and_later_members_still_restart`.
fn run_lifecycle_on(
    env: &dyn ServiceEnv,
    host: &dyn RestartHost,
    verb: Verb,
    members: &[String],
    yes: bool,
    json: bool,
) -> (i32, Vec<LifecycleOutcome>) {
    let (selected, unknown) = select_members(members);
    if !unknown.is_empty() {
        let msg = format!("unknown member(s): {}", unknown.join(", "));
        if json {
            let _ = render_json(&serde_json::json!({ "command": verb.name(), "error": msg }));
        } else {
            eprintln!("tctl {}: {msg}", verb.name());
        }
        return (3, Vec::new());
    }

    let ordered = order_for(verb, &selected);
    if ordered.is_empty() {
        eprintln!("tctl {}: no daemon members selected", verb.name());
        return (0, Vec::new());
    }

    // #10975: act only on members present on this host. Sits before the
    // prompt so the prompt lists only what will be acted on.
    let (mut present, mut absent, mut unprobed) = (Vec::new(), Vec::new(), Vec::new());
    for m in ordered {
        match member_installed(env, &m.binary) {
            Ok(true) => present.push(m),
            Ok(false) => absent.push(m),
            Err(e) => unprobed.push(probe_failed(verb, &m, &e)),
        }
    }
    if !members.is_empty() && !absent.is_empty() {
        let msg = absent
            .iter()
            .map(|m| format!("{}: not installed", m.crate_name))
            .collect::<Vec<_>>()
            .join("; ");
        if json {
            let _ = render_json(&serde_json::json!({ "command": verb.name(), "error": msg }));
        } else {
            eprintln!("tctl {}: {msg}", verb.name());
        }
        return (2, Vec::new());
    }

    if !present.is_empty() && !yes && !json && super::progress_ui::is_tty() {
        let names: Vec<&str> = present.iter().map(|m| m.crate_name.as_str()).collect();
        let q = format!(
            "{} {} daemon(s): {}? ",
            verb.name(),
            present.len(),
            names.join(", ")
        );
        if !super::progress_ui::prompt_yes_no(&q) {
            eprintln!("tctl {}: aborted (no confirmation).", verb.name());
            return (3, Vec::new());
        }
    }

    let skipped = absent.iter().map(|m| LifecycleOutcome {
        member: m.crate_name.clone(),
        ok: true,
        detail: NOT_INSTALLED_NOTE.to_owned(),
    });
    // #11086: on Linux, restart runs the install-dir binary and checks the
    // running version; macOS and start/stop keep the strategy dispatch.
    let linux_restart = verb == Verb::Restart && !cfg!(target_os = "macos");
    let applied = present.iter().map(|m| {
        let result = if linux_restart {
            restart_on_linux(env, host, m)
        } else {
            apply_to_member(env, verb, m)
        };
        match result {
            Ok(detail) => LifecycleOutcome {
                member: m.crate_name.clone(),
                ok: true,
                detail,
            },
            Err(e) => {
                eprintln!("tctl {}: {}: {e:#}", verb.name(), m.crate_name);
                LifecycleOutcome {
                    member: m.crate_name.clone(),
                    ok: false,
                    detail: e.to_string(),
                }
            }
        }
    });
    let outcomes: Vec<LifecycleOutcome> =
        unprobed.into_iter().chain(skipped).chain(applied).collect();

    let report = LifecycleReport::build(verb, outcomes);
    if json {
        if render_json(&report).is_err() {
            eprintln!("tctl {}: failed to write JSON output", verb.name());
            return (1, report.members);
        }
    } else {
        for m in &report.members {
            let mark = if m.ok { "ok" } else { "FAILED" };
            println!("  {:<18} {:<8} {}", m.member, mark, m.detail);
        }
    }
    (report.exit_code(), report.members)
}

/// Bounce ONE member, connection-safely, by its lifecycle strategy (#4964).
///
/// Why: `tctl upgrade` places a new binary and then needs the running daemon to
/// actually start executing it. Before #4964 it called
/// `trusty_common::update::upgrade_and_restart`, whose restart mechanism is
/// `std::process::exit(1)` plus launchd `KeepAlive` — correct for the daemon
/// restarting ITSELF, and a guaranteed no-op when the caller is `tctl`, a
/// terminal process launchd does not supervise. Exposing the restart `tctl
/// restart` already performs, rather than writing a second one, is what keeps
/// the #4470 port guard, the bootout-before-bootstrap ordering, and the
/// `ExitTimeOut` drain window applying to upgrades too.
///
/// What: [`apply_to_member`] with [`Verb::Restart`] over [`RealServiceEnv`], for
/// a member synthesised from `binary` + `manage` (the only two fields the
/// restart path reads). #10975: [`launchd_preflight`] runs here too, so a
/// member installed with no plist gets a clear note, never launchd's error 5.
///
/// Test: `super::upgrade::tests::restart_plan_daemons_restart`,
/// `super::upgrade::tests::restart_plan_non_daemon_is_a_noop`,
/// `super::upgrade::tests::restart_plan_launchd_member_off_macos_is_manual`
/// pin the caller's dispatch (in `upgrade_tests.rs`); the
/// `launchctl`/subprocess calls are side-effecting and never run in unit
/// tests.
pub fn restart_member(binary: &str, manage: ManageStrategy) -> anyhow::Result<String> {
    let m = StableMember {
        crate_name: binary.to_owned(),
        binary: binary.to_owned(),
        daemon: manage != ManageStrategy::None,
        manage,
        required: true,
        soft: false,
        internal: false,
        no_contract_verbs: false,
    };
    apply_to_member(&RealServiceEnv, Verb::Restart, &m)
}

/// Start ONE launchd member the way `tctl start` does (#12849).
///
/// Why: `tctl up`'s console stage spawned `trusty-console start`, a verb the
/// console has on Linux only (#11085), so on macOS it could not start the
/// console at all, let alone a disabled one.
/// What: [`apply_to_member`] with [`Verb::Start`] over [`RealServiceEnv`]: the
/// launchd preflight, then [`launchd_start`] — enable, then bootstrap or
/// `service install`.
/// Test: the decision is `start_enables_before_it_bootstraps_12849` and its
/// siblings over the fake host; this wrapper only binds the real seam.
pub fn start_member(binary: &str) -> anyhow::Result<String> {
    let m = StableMember {
        crate_name: binary.to_owned(),
        binary: binary.to_owned(),
        daemon: true,
        manage: ManageStrategy::Launchd,
        required: true,
        soft: false,
        internal: false,
        no_contract_verbs: false,
    };
    apply_to_member(&RealServiceEnv, Verb::Start, &m)
}

/// Restart ONE member on Linux and check that it runs the installed version
/// (#11086).
///
/// Why: a `restart` that exits 0 does not prove the daemon now runs the binary
/// `tctl upgrade` placed, and a PATH lookup can restart a different copy.
/// What: a launchd member without Linux verbs goes to [`apply_to_member_in`],
/// which prints the manual note. Otherwise the member restarts through
/// [`apply_to_member_in`] with the install dir: the `Launchd` arm runs
/// `<install dir>/<binary> restart`, and trusty-mpm's `OwnVerb` arm is handed
/// the absolute `<install dir>/tm`. A failed restart is `Err`, and no version
/// is read. Then the installed version comes from `<install dir>/<binary>
/// --version` (`tm` for trusty-mpm), and [`linux::verdict`] compares it with
/// the health probe's running version.
/// Test: `linux_restart_runs_the_install_dir_binary_not_the_path_decoy`,
/// `installed_version_comes_from_the_binary_not_crates_toml`,
/// `mpm_installed_version_comes_from_tm_not_the_shim`,
/// `running_version_mismatch_is_failed_with_both_versions`,
/// `refused_health_probe_after_restart_is_failed`,
/// `rejected_restart_is_failed_and_later_members_still_restart`.
fn restart_on_linux(
    env: &dyn ServiceEnv,
    host: &dyn RestartHost,
    m: &StableMember,
) -> anyhow::Result<String> {
    let dir = host.install_dir();
    if m.manage == ManageStrategy::Launchd && !linux::has_linux_verbs(&m.binary) {
        return apply_to_member_in(env, &dir, Verb::Restart, m);
    }
    let exe = dir.join(linux::daemon_binary(&m.binary));
    let mut target = m.clone();
    if m.manage == ManageStrategy::OwnVerb {
        // #11086: `own_verb_control` runs `binary` as given, so an absolute
        // path keeps the PATH lookup out of trusty-mpm's restart.
        target.binary = exe
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("install path {} is not UTF-8", exe.display()))?
            .to_owned();
    }
    let restarted = apply_to_member_in(env, &dir, Verb::Restart, &target)?;
    let installed = linux::installed_version(&exe)?;
    let health = host.probe_health(&m.binary, m.manage);
    linux::verdict(&restarted, &installed, &health).map_err(anyhow::Error::msg)
}

/// Apply a lifecycle verb to a single member, with the default install dir.
///
/// Why: `tctl upgrade`'s [`restart_member`] and the non-Linux-restart verbs
/// need no injected install dir.
/// What: [`apply_to_member_in`] with [`crate::download::install_dir_or_fallback`].
/// Test: `tests::own_verb_path_for_absent_binary_errors`,
/// `tests::loaded_label_without_plist_errors_before_bootout`.
fn apply_to_member(env: &dyn ServiceEnv, verb: Verb, m: &StableMember) -> anyhow::Result<String> {
    apply_to_member_in(env, &crate::download::install_dir_or_fallback(), verb, m)
}

/// Apply a lifecycle verb to a single member, dispatching on its strategy.
///
/// Why: launchd and process-managed members need different mechanisms; this is
/// the one place that branches on [`ManageStrategy`].
/// What: `Launchd` → [`launchd_preflight`], then [`launchd_control`] (macOS
/// `launchctl`) unless the preflight answered; off macOS, a `Restart` of a
/// member with Linux verbs runs `<install_dir>/<binary> restart` instead
/// (#11086); `OwnVerb` → `<binary> <verb>` subprocess; `None` → a no-op note,
/// worded per whether the member is a non-daemon or one whose service is
/// retired (#6290, #6350). Returns a human detail string on success.
/// Test: `tests::own_verb_path_for_absent_binary_errors`,
/// `tests::loaded_label_without_plist_errors_before_bootout`,
/// `linux_restart_runs_the_install_dir_binary_not_the_path_decoy`; the
/// launchctl calls themselves are side-effecting.
fn apply_to_member_in(
    env: &dyn ServiceEnv,
    install_dir: &Path,
    verb: Verb,
    m: &StableMember,
) -> anyhow::Result<String> {
    match m.manage {
        ManageStrategy::Launchd => {
            // #11086: a Linux restart runs the daemon's own verb by absolute
            // path; macOS keeps the launchd path unchanged.
            if !cfg!(target_os = "macos")
                && verb == Verb::Restart
                && linux::has_linux_verbs(&m.binary)
            {
                return linux::run_restart_verb(&install_dir.join(&m.binary));
            }
            match launchd_preflight(env, verb, &m.binary, cfg!(target_os = "macos"))? {
                Some(note) => Ok(note),
                None => launchd_control(env, verb, &m.binary),
            }
        }
        ManageStrategy::OwnVerb => own_verb_control(env, verb, &m.binary),
        // #6290, #6350: a member whose service is RETIRED lands here too, and
        // that is the point — reaching `launchd_control` would bootstrap the
        // very unit the retirement evicts. It is not a non-daemon, though, so
        // the note says which of the two it is.
        ManageStrategy::None if super::service_bootstrap::member_has_retired_service(&m.binary) => {
            Ok("skipped (launchd service retired; nothing supervises it)".to_owned())
        }
        ManageStrategy::None => Ok("skipped (not a daemon)".to_owned()),
    }
}

/// Decide, before any `launchctl` call, whether a stop or restart can proceed
/// for a launchd member whose plist is absent (#10975).
///
/// Why: with no plist, `restart_gracefully` boots the label out and then fails
/// to bootstrap it (`Bootstrap failed: 5: Input/output error`). If the label
/// was loaded, that bootout killed a running daemon that nothing can bring
/// back. `tctl upgrade` reaches the same path through [`restart_member`].
/// What: `Ok(None)` (proceed) off macOS, where `launchd_control`'s stub answers
/// as before; for `Start`, whose plist-absent case is the #2556 `service
/// install`; and whenever the plist is present. With the plist absent: a loaded
/// label is an `Err` naming the missing plist; an unloaded one is
/// `Ok(Some(note))`, a skip with no `launchctl` call. A probe that could not
/// run is an `Err` naming it. `macos` is a parameter, as in `upgrade.rs`'s
/// `restart_plan`, so both arms are testable on every host.
/// Test: `tests::loaded_label_without_plist_errors_before_bootout`,
/// `tests::preflight_skips_an_unloaded_member_without_plist`,
/// `tests::failed_presence_probe_is_an_error_not_a_skip`.
fn launchd_preflight(
    env: &dyn ServiceEnv,
    verb: Verb,
    binary: &str,
    macos: bool,
) -> anyhow::Result<Option<String>> {
    // #10975 review: a probe error must never fall through to the skip below.
    let probe = |r: Result<bool, String>| {
        r.map_err(|e| anyhow::anyhow!("cannot tell whether {binary} is installed: {e}"))
    };
    if !macos || verb == Verb::Start || probe(env.probe_plist(binary))? {
        return Ok(None);
    }
    let label = super::plist_label::plist_label_for(binary);
    if probe(env.probe_loaded(binary))? {
        anyhow::bail!(
            "{label} is loaded but its launchd plist is gone; refusing to boot it out, \
             because launchd could not bootstrap it again (`tctl start {binary}` \
             reinstalls the plist)"
        );
    }
    Ok(Some(format!(
        "skipped (no launchd plist for {label} and it is not loaded; \
         `tctl start {binary}` installs the service)"
    )))
}

/// Drive a launchd-managed member via `launchctl bootstrap`/`bootout`.
///
/// Why: the shared daemons register `~/Library/LaunchAgents/<label>.plist`;
/// controlling them means bootstrapping/bootouting that agent (graceful SIGTERM
/// on bootout, #534). The label is resolved via the verified override table in
/// [`super::plist_label`].
/// What (macOS): builds a minimal `LaunchdConfig` carrying only the resolved
/// `label` (the field `bootout`/`bootstrap` actually use) and calls `bootout`
/// (stop), `bootstrap` (start), or both (restart). For `Start` (#2556) the
/// "plist must already exist" assumption is relaxed: if no plist is present for
/// this tctl-managed member, it runs the daemon's own `<binary> service
/// install` (which writes AND bootstraps the plist) instead of failing. On
/// non-macOS this is unsupported (launchd is macOS-only) and returns an error.
///
/// 🔴 (#4470) Every branch that issues a `launchctl bootstrap` — or a `service
/// install`, which bootstraps — is gated first by
/// [`super::port_guard::guard_bootstrap`], the same check `tctl install` uses.
/// `bootstrap` exits 0 even when a foreign, unsupervised process already owns
/// the daemon's port, so an ungated one reports success while that process
/// keeps serving the port (#4230). For `Restart` the gate runs BEFORE the
/// `bootout`, so a refusal never stops a running daemon and then declines to
/// bring it back — the fail-open shape where the failure branch has already
/// advanced state.
/// Test: the `Start` plist-presence decision is pinned by
/// `super::service_bootstrap::tests::start_plan_maps_presence` and the guard
/// policy by `super::port_guard::tests`; the actual `launchctl`/subprocess
/// calls are side-effecting and never run in unit tests.
#[cfg(target_os = "macos")]
fn launchd_control(env: &dyn ServiceEnv, verb: Verb, binary: &str) -> anyhow::Result<String> {
    use trusty_common::launchd::{KeepAlive, LaunchdConfig};

    // Only `label` matters for bootout/bootstrap; the rest are inert because we
    // never render or install a plist here (the daemon's own `service install`
    // did that — and, for Start on a fresh machine, we now trigger it below).
    let cfg = LaunchdConfig {
        label: super::plist_label::plist_label_for(binary),
        exe_path: std::path::PathBuf::from(binary),
        args: Vec::new(),
        log_dir: std::path::PathBuf::from("/tmp"),
        keep_alive: KeepAlive::Always,
        throttle_interval: 0,
        env_vars: Vec::new(),
        fd_limit: None,
        working_directory: None,
    };
    match verb {
        Verb::Stop => {
            cfg.bootout()?;
            Ok(format!("booted out {}", cfg.label))
        }
        // #12849: enable, then bootstrap or install, through the seam.
        Verb::Start => launchd_start(env, binary),
        Verb::Restart => {
            // #4470: gate BEFORE the bootout, never after. Refusing after a
            // successful bootout would stop the daemon and then decline to
            // start it — a guard that makes things worse when it fires. A
            // correctly supervised daemon holds its own port here, so this
            // check passes for the ordinary restart.
            env.port_guard(binary).map_err(anyhow::Error::msg)?;
            // #6618: this used to be `bootout()` then `bootstrap()` back to
            // back. `launchctl bootout` returns when the unload is ACCEPTED,
            // not when the job is gone, so the bootstrap reached launchd while
            // the label was still registered and was refused with `Bootstrap
            // failed: 5: Input/output error`. `restart_gracefully` waits the
            // label out of launchd first, quiesces a unit whose loaded grace is
            // too short for the daemon's flush (the #6590 guard `service
            // install` already ran), and retries the bootstrap once after a
            // second wait. Its error still says the daemon WAS stopped, which
            // is the state change the operator's next action depends on.
            let restarted = cfg.restart_gracefully()?;
            Ok(format!(
                "restarted {} (waited {}s for launchd to unload; {} bootstrap attempt(s))",
                cfg.label,
                restarted.unload.waited_secs(),
                restarted.attempts
            ))
        }
    }
}

/// `tctl start` for one launchd member: enable, then load it (#12849).
///
/// Why: a label launchd has marked disabled is not loaded at login, and
/// `launchctl bootstrap` refuses it, so the console stayed down after a reboot
/// and `tctl start` could not bring it back. `tctl up` starts the console
/// through here too.
/// What: `launchctl enable` first, always — a no-op on an enabled label, and
/// its failure is an `Err` carrying launchctl's stderr. Then, with the plist
/// present (#2556): a loaded label is left running (#2566 review item 4;
/// "loaded" says nothing about health, #2573), otherwise the #4470 port guard
/// and a bootstrap of the existing plist, which is never rewritten. With the
/// plist absent: the port guard, then the daemon's own `service install`
/// (#4964: `None`, so it keeps the `PATH` lookup).
/// Test: `start_enables_before_it_bootstraps_12849`,
/// `start_reports_a_failed_bootstrap_12849`,
/// `start_with_a_failed_enable_loads_nothing_12849`,
/// `start_installs_a_member_whose_plist_is_absent`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn launchd_start(env: &dyn ServiceEnv, binary: &str) -> anyhow::Result<String> {
    use super::service_bootstrap::{start_plan, StartPlan};

    let label = super::plist_label::plist_label_for(binary);
    env.enable(binary)?;
    // #10975: read through the seam, so a fake host drives this branch.
    match start_plan(env.plist_present(binary)) {
        StartPlan::Bootstrap => {
            if env.is_loaded(binary) {
                return Ok(format!("{label} already loaded (skipped restart)"));
            }
            env.port_guard(binary).map_err(anyhow::Error::msg)?;
            env.bootstrap_fallback(binary)?;
            Ok(format!("bootstrapped {label}"))
        }
        StartPlan::ServiceInstall => {
            env.port_guard(binary).map_err(anyhow::Error::msg)?;
            env.run_service_install(binary, None).map_err(|e| {
                anyhow::anyhow!("no launchd plist for {binary} and `service install` failed: {e}")
            })?;
            Ok(format!("installed + bootstrapped {label}"))
        }
    }
}

/// Non-macOS stub: launchd is unavailable, so launchd control is unsupported.
///
/// Why: the crate must compile on Linux/CI; launchd lifecycle is macOS-only.
/// What: always returns an error naming the manual step
/// ([`manual_lifecycle_note`]).
/// Test: `linux_lifecycle_output_never_says_macos_only`.
#[cfg(not(target_os = "macos"))]
fn launchd_control(_env: &dyn ServiceEnv, verb: Verb, binary: &str) -> anyhow::Result<String> {
    // #11086: say what the operator must do, not the platform limit.
    anyhow::bail!("{}", manual_lifecycle_note(verb.name(), binary))
}

/// Drive a process-managed member via its own `<binary> <verb>` subcommand.
///
/// Why: trusty-mpm is NOT launchd-managed — it ships `trusty-mpm start|stop|
/// restart` that spawn/`pkill` the daemon. Shelling to those is the only correct
/// way to control its lifecycle (#1332 decision 3).
/// What: spawns `<binary> <verb>`; maps a non-zero exit into an `Err`.
///
/// #4964: `binary` is resolved through `which::which`, so the process this
/// bounces is whichever copy wins `$PATH` — NOT necessarily the concrete path
/// `tctl upgrade` just wrote and health-gated before calling
/// [`restart_member`]. On a host with two copies on `PATH` the upgrade can
/// therefore restart a different binary than the one it verified. Left as-is
/// deliberately: the fix is one destination (Phase 3), not a second
/// path-threading change here.
///
/// Test: side-effecting subprocess; never exercised in unit tests.
fn own_verb_control(env: &dyn ServiceEnv, verb: Verb, binary: &str) -> anyhow::Result<String> {
    // #10975: presence through the seam, so a fake host never spawns the binary.
    if !env.binary_resolves(binary) {
        anyhow::bail!("{binary} is not installed (not on PATH)");
    }
    let status = std::process::Command::new(binary)
        .arg(verb.name())
        .status()
        .map_err(|e| anyhow::anyhow!("failed to spawn `{binary} {}`: {e}", verb.name()))?;
    if status.success() {
        Ok(format!("{binary} {} ok", verb.name()))
    } else {
        anyhow::bail!("`{binary} {}` exited with {status}", verb.name())
    }
}

#[cfg(test)]
#[path = "lifecycle_tests.rs"]
mod tests;

// #11086: the Linux restart path; stub binaries are `#!/bin/sh` scripts.
#[cfg(all(test, unix, not(target_os = "macos")))]
#[path = "lifecycle_linux_tests.rs"]
mod linux_tests;
