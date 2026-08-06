//! `tctl upgrade` — confirm-then-apply upgrades, then restart daemons (#1316).
//!
//! Why: The mutating half of the update flow. The #1316 added requirement makes
//! the safety property explicit: present the available updates and apply them
//! ONLY after confirmation (`--yes` skips the prompt for automation). Daemons
//! are restarted cleanly after upgrade via `upgrade_and_restart` so launchd-
//! supervised members come back on the new binary.
//!
//! What: Gathers candidates (`update_engine`), runs the pure confirm-then-apply
//! gate (`decide_apply`), and — only on `Apply` — upgrades each member. Daemons
//! go through `upgrade_and_restart` (cargo install + health-gate + connection-
//! safe restart); non-daemons go through `perform_upgrade` + `verify_installed_
//! binary`. Progress rows render via `trusty-progress`. `--check` is a read-only
//! alias for `tctl updates`.
//!
//! Test: `tests` covers the decision routing and the JSON report shaping; the
//! actual `cargo install` + restart path is side-effecting.

use serde::Serialize;
use tokio::runtime::Handle;
use trusty_progress::{Component, ComponentTracker};

use super::progress_ui::{is_tty, narrator, prompt_yes_no};
use super::runtime::with_runtime;
use super::shadow_check;
use super::stable_set::select_members;
use super::update_engine::{
    decide_apply, gather_candidates, ApplyDecision, ApplyInputs, UpdateCandidate,
};
use crate::output::render_json;

/// One member's upgrade outcome for the report.
///
/// Why: Typed per-member result keeps machine output stable + testable.
/// What: `member` crate name; `ok` success; `detail` human note / error / hint.
/// `shadow_ok` / `shadow_detail` mirror `install::InstallOutcome`'s fields of
/// the same name. `shadow_ok` is `false` when the just-upgraded binary is
/// provably NOT the copy that will run: shadowed on `$PATH` by a stale copy
/// (#3554, the non-daemon branches), or — for a daemon — not the file its
/// launchd plist starts (#4964). Never a silent success.
/// Test: `tests::report_serialises`, `tests::applied_report_all_ok`,
/// `tests::applied_report_all_ok_reflects_shadow_failure`.
#[derive(Clone, Debug, Serialize)]
pub struct UpgradeOutcome {
    /// Crate name upgraded.
    pub member: String,
    /// Whether the upgrade (+ restart for daemons) succeeded.
    pub ok: bool,
    /// Human detail: applied version, restart hint, or error.
    pub detail: String,
    /// `false` when the just-upgraded binary is provably not the copy that
    /// will run — `$PATH`-shadowed by a stale copy (#3554), or a daemon whose
    /// launchd plist starts a different file (#4964); `true` when clear, not
    /// checked, or not applicable (a binary-upgrade failure).
    pub shadow_ok: bool,
    /// Human note for the shadow-detection outcome (empty when `shadow_ok`).
    pub shadow_detail: String,
}

/// The aggregate upgrade report.
///
/// Why: `--json` consumers want the whole rollup + a `status` discriminator that
/// distinguishes "applied", "declined", "needs-confirmation", and "nothing".
/// What: Holds the status string, the candidates considered, the per-member
/// outcomes, and `all_ok`.
/// Test: `tests::report_serialises`.
#[derive(Clone, Debug, Serialize)]
pub struct UpgradeReport {
    /// Fixed command tag.
    pub command: &'static str,
    /// `applied` | `declined` | `needs_confirmation` | `nothing_to_do`.
    pub status: &'static str,
    /// The candidates considered (always populated for transparency).
    pub candidates: Vec<UpdateCandidate>,
    /// Per-member outcomes (only populated when `status == "applied"`).
    pub members: Vec<UpgradeOutcome>,
    /// Whether every applied member succeeded (true when nothing was applied).
    pub all_ok: bool,
}

impl UpgradeReport {
    /// Build a non-applying report (declined / needs-confirmation / nothing).
    ///
    /// Why: The three non-mutating outcomes share a shape (no member outcomes).
    /// What: Sets `members = []`, `all_ok = true`.
    /// Test: `tests::report_serialises`.
    fn non_applying(status: &'static str, candidates: Vec<UpdateCandidate>) -> Self {
        Self {
            command: "upgrade",
            status,
            candidates,
            members: Vec::new(),
            all_ok: true,
        }
    }

    /// Build an applied report from per-member outcomes.
    ///
    /// Why: Centralises the `all_ok` derivation for the applied path — must
    /// not report success while a genuine PATH-shadow condition (#3554)
    /// leaves the just-upgraded binary unreachable from a plain shell
    /// invocation, mirroring `install::InstallReport::build`'s treatment of
    /// `shadow_ok`.
    /// What: Sets `status = "applied"`, `all_ok = every outcome ok AND
    /// shadow_ok`.
    /// Test: `tests::applied_report_all_ok`,
    /// `tests::applied_report_all_ok_reflects_shadow_failure`.
    fn applied(candidates: Vec<UpdateCandidate>, members: Vec<UpgradeOutcome>) -> Self {
        let all_ok = members.iter().all(|m| m.ok && m.shadow_ok);
        Self {
            command: "upgrade",
            status: "applied",
            candidates,
            members,
            all_ok,
        }
    }

    /// Process exit code per status.
    ///
    /// Why: Automation branches on this.
    /// What: `applied` → 0 if all_ok else 2; `needs_confirmation` → 3 (could not
    /// confirm — automation should pass `--yes`); `declined` → 4 (user said no);
    /// `nothing_to_do` → 0.
    /// Test: `tests::exit_codes_per_status`.
    fn exit_code(&self) -> i32 {
        match self.status {
            "applied" => {
                if self.all_ok {
                    0
                } else {
                    2
                }
            }
            "needs_confirmation" => 3,
            "declined" => 4,
            _ => 0,
        }
    }
}

/// Handle `tctl upgrade [<members>…] [--check] [--latest] [--exclude-self]`.
///
/// Why: Phase-1 confirm-then-apply upgrade (#1316 priority 2 + 3).
///
/// What: With `--check`, delegates to the read-only `updates` listing. Otherwise
/// gathers candidates, presents them, runs the pure confirm-then-apply gate, and
/// applies only on `Apply`. `exclude_self` drops `trusty-installer`/`tctl` from
/// the set (avoids upgrading the running binary mid-flight). Returns the exit code.
///
/// Test: `tests::run_check_is_readonly` (delegation); the apply path is
/// side-effecting and validated manually.
pub fn run(
    check: bool,
    latest: bool,
    exclude_self: bool,
    yes: bool,
    members: &[String],
    json: bool,
) -> i32 {
    // --check is a read-only alias for `tctl updates`.
    if check {
        return super::updates::run(latest, json);
    }

    let (mut selected, unknown) = select_members(members);
    if !unknown.is_empty() {
        let msg = format!("unknown member(s): {}", unknown.join(", "));
        if json {
            if render_json(&serde_json::json!({"command":"upgrade","error":msg})).is_err() {
                eprintln!("tctl upgrade: failed to write JSON output");
                return 1;
            }
        } else {
            eprintln!("tctl upgrade: {msg}");
        }
        return 3;
    }
    if exclude_self {
        // Exclude both the primary name and the transitional alias binary name
        // so --exclude-self works regardless of which binary the user invoked.
        // Also exclude "tctl" by binary name as belt-and-suspenders: trusty-installer
        // is not in stable_set(), so this guard would only fire if the alias were
        // ever added to the set — but we want to be explicit about the intent.
        selected.retain(|m| {
            m.crate_name != "trusty-installer"
                && m.binary != "trusty-installer"
                && m.binary != "tctl"
        });
    }

    // Build ONE runtime for the whole command: candidate gathering and applying
    // share the same handle (no per-future runtime construction, no nested
    // runtime panic risk).
    let report = with_runtime(|handle| {
        let candidates = handle.block_on(gather_candidates(&selected));
        resolve_and_apply(handle, candidates, yes, json)
    });
    if json {
        // A failed machine-readable write must not exit 0: automation would
        // read success from the exit code while the JSON never arrived.
        if render_json(&report).is_err() {
            eprintln!("tctl upgrade: failed to write JSON output");
            return 1;
        }
    } else {
        print_human(&report);
    }
    report.exit_code()
}

/// Present candidates, run the confirm-then-apply gate, and apply on `Apply`.
///
/// Why: The single place the #1316 safety property is enforced at the command
/// layer — it threads `decide_apply` between "what's available" and "do it".
///
/// What: Lists candidates (human/stderr), computes the [`ApplyInputs`] from
/// `--yes` + the TTY + (when prompting) an interactive yes/no, and matches the
/// resulting [`ApplyDecision`] into an [`UpgradeReport`]. Only `Apply` mutates.
///
/// Test: `tests::run_check_is_readonly`; the apply branch is side-effecting.
fn resolve_and_apply(
    handle: &Handle,
    candidates: Vec<UpdateCandidate>,
    yes: bool,
    json: bool,
) -> UpgradeReport {
    let has_candidates = !candidates.is_empty();

    if has_candidates && !json {
        let narr = narrator(json);
        let _ = narr.info(&format!("{} update(s) available:", candidates.len()));
        for c in &candidates {
            let installed = c.installed.as_deref().unwrap_or("(absent)");
            let _ = narr.info(&format!("  {} {} → {}", c.crate_name, installed, c.latest));
        }
    }

    // Probe the TTY exactly once and reuse the single binding for both the
    // prompt gate and `decide_apply`. If these ever disagreed (two separate
    // `is_tty()` calls), the user could answer "yes" yet `decide_apply` see
    // `is_tty=false` → NeedsConfirmation (silent refusal), or vice versa.
    let tty = is_tty();

    // Only prompt when we actually need to (candidates, no --yes, on a TTY).
    let interactive_consent = if should_prompt(has_candidates, yes, tty, json) {
        prompt_yes_no("Apply these upgrades now?")
    } else {
        false
    };

    let decision = decide_apply(build_apply_inputs(
        has_candidates,
        yes,
        tty,
        interactive_consent,
    ));

    match decision {
        ApplyDecision::NothingToDo => UpgradeReport::non_applying("nothing_to_do", candidates),
        ApplyDecision::NeedsConfirmation => {
            UpgradeReport::non_applying("needs_confirmation", candidates)
        }
        ApplyDecision::Decline => UpgradeReport::non_applying("declined", candidates),
        ApplyDecision::Apply => {
            let outcomes = handle.block_on(apply_all(&candidates, json));
            UpgradeReport::applied(candidates, outcomes)
        }
    }
}

/// Decide whether to show the interactive confirmation prompt.
///
/// Why: Extracted as a pure predicate so the prompt gate and the
/// [`ApplyInputs`] fed to `decide_apply` are guaranteed to read the *same*
/// `tty` value (see `resolve_and_apply`). A divergence here would let the user
/// consent on a prompt that `decide_apply` then treats as non-interactive.
/// What: Prompt only when there are candidates, `--yes` was not passed, we are
/// on a TTY, and we are not in `--json` mode.
/// Test: `tests::prompt_gate_matches_apply_inputs`.
fn should_prompt(has_candidates: bool, yes: bool, tty: bool, json: bool) -> bool {
    has_candidates && !yes && tty && !json
}

/// Build the [`ApplyInputs`] for the gate from a single `tty` probe.
///
/// Why: Centralising construction guarantees the `is_tty` field carries the
/// exact `tty` binding used by `should_prompt` — the consent and TTY values fed
/// to `decide_apply` can never disagree.
/// What: Threads the four decision inputs into an [`ApplyInputs`].
/// Test: `tests::prompt_gate_matches_apply_inputs`.
fn build_apply_inputs(
    has_candidates: bool,
    yes: bool,
    tty: bool,
    interactive_consent: bool,
) -> ApplyInputs {
    ApplyInputs {
        has_candidates,
        yes,
        is_tty: tty,
        interactive_consent,
    }
}

/// One candidate's health-gate result, carrying the shadow-check outcome
/// alongside the human detail string (#3554).
///
/// Why: `upgrade_one` needs to convey more than "succeeded with this detail"
/// for the non-daemon branches — a genuine PATH shadow must reach
/// `apply_all`'s `UpgradeOutcome` without collapsing into the plain success
/// path. A small typed return keeps that distinction explicit rather than
/// smuggling it through the detail string.
/// What: `detail` is the human-facing note; `shadow_ok`/`shadow_detail`
/// mirror `UpgradeOutcome`'s fields of the same name.
struct UpgradeDetail {
    detail: String,
    shadow_ok: bool,
    shadow_detail: String,
}

impl UpgradeDetail {
    /// A clean success with no shadow check performed or nothing found
    /// (the daemon-restart path; see `upgrade_one`'s doc for why that path
    /// does not run `shadow_check`).
    fn ok(detail: String) -> Self {
        Self {
            detail,
            shadow_ok: true,
            shadow_detail: String::new(),
        }
    }

    /// Fold a `shadow_check::detect` result into the detail: `None` (clear)
    /// stays a plain success; `Some(report)` flips `shadow_ok` to `false`
    /// and carries the actionable message.
    fn from_shadow(detail: String, shadow: Option<shadow_check::ShadowReport>) -> Self {
        match shadow {
            Some(report) => Self {
                detail,
                shadow_ok: false,
                shadow_detail: report.message(),
            },
            None => Self::ok(detail),
        }
    }

    /// The binary upgraded, but the daemon's launchd plist starts a DIFFERENT
    /// file, so no restart was attempted (#4964).
    ///
    /// Why: `launchctl bootstrap` loads the plist as written; it never
    /// re-renders it. `ProgramArguments[0]` is whatever `current_exe()` was the
    /// last time that daemon's own `service install` ran, which on a host where
    /// `tctl install` took its cargo fallback is `$CARGO_HOME/bin/<binary>` —
    /// not the `~/.local/bin/<binary>` the prebuilt path just wrote. Bouncing
    /// launchd there would restart the daemon onto the copy it was already
    /// running and drop live connections for nothing, so the restart is skipped
    /// and the mismatch reported. Routed through `shadow_ok` because it is the
    /// same class of failure the field already carries: the binary that was
    /// upgraded is not the binary that will run.
    /// What: `shadow_ok = false` with a message naming both paths and the
    /// command that re-points the plist.
    /// Test: `tests::plist_mismatch_detail_flips_shadow_ok_and_names_both_paths`.
    fn plist_elsewhere(
        detail: String,
        placed: &std::path::Path,
        program: &std::path::Path,
    ) -> Self {
        Self {
            detail,
            shadow_ok: false,
            shadow_detail: format!(
                "NOT RESTARTED: the new binary is at {}, but this daemon's launchd plist \
                 starts {} — restarting would have relaunched the copy already running. \
                 Re-point the plist with `{} service install`.",
                placed.display(),
                program.display(),
                placed.display(),
            ),
        }
    }
}

/// What `upgrade_one` does once the prebuilt download has placed the binary.
///
/// Why (#4964): this branch used to call
/// `trusty_common::update::upgrade_and_restart` for a daemon, whose first act
/// is `cargo install <crate> --locked` — a from-source rebuild into a different
/// directory, spawned unconditionally, so a machine with no Rust toolchain
/// failed the upgrade AFTER the binary had already landed. Naming the two
/// post-placement paths as data keeps that decision assertable in a unit test,
/// and makes reverting the call site a compile-gate failure (this function has
/// no other caller, so `-D warnings` catches an orphaned copy) rather than a
/// silent return of the defect.
///
/// What: [`PostPrebuiltAction::ActivateDaemon`] for a daemon — health-gate the
/// concrete placed path, then make launchd run it; NEVER `cargo install`, the
/// file is already on disk. [`PostPrebuiltAction::ShadowCheck`] otherwise —
/// health-gate, then check whether `$PATH` resolves to the placed copy.
///
/// Test: `tests::post_prebuilt_action_never_reinstalls_a_daemon`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PostPrebuiltAction {
    /// Daemon: health-gate the placed path, then restart it through launchd.
    ActivateDaemon,
    /// Non-daemon: health-gate the placed path, then run the PATH-shadow check.
    ShadowCheck,
}

/// Choose the post-placement path for a candidate — see [`PostPrebuiltAction`].
///
/// Test: `tests::post_prebuilt_action_never_reinstalls_a_daemon`.
fn post_prebuilt_action(daemon: bool) -> PostPrebuiltAction {
    if daemon {
        PostPrebuiltAction::ActivateDaemon
    } else {
        PostPrebuiltAction::ShadowCheck
    }
}

/// Whether a daemon's launchd plist will actually start the binary just placed.
///
/// Why (#4964): `LaunchdConfig::bootstrap` loads the plist FILE; it does not
/// re-render it, and `lifecycle::launchd_control` builds a label-only config
/// whose `exe_path` is an inert placeholder. So a restart activates whatever
/// `ProgramArguments[0]` already says. Claiming "restarted" after placing a
/// binary somewhere else is a false success report — worse than the
/// manual-restart hint the pre-#4964 code returned, because it asserts
/// something untrue.
/// What: [`PlistTarget::Matches`] when the plist's first program argument is
/// the placed file; [`PlistTarget::Elsewhere`] when it is provably a different
/// file; [`PlistTarget::Unverifiable`] when there is no plist or its program
/// path cannot be read — nothing then contradicts a restart, so the restart
/// proceeds.
/// Test: `tests::classify_plist_target_maps_the_three_states`.
#[derive(Clone, Debug, PartialEq, Eq)]
enum PlistTarget {
    /// The plist starts exactly the binary that was placed.
    Matches,
    /// The plist starts a different file; the payload is that file.
    Elsewhere(std::path::PathBuf),
    /// No plist, or its `ProgramArguments[0]` could not be read.
    Unverifiable,
}

/// The pure comparison behind [`plist_target_for`] — see [`PlistTarget`].
///
/// What: `None` program → `Unverifiable`. Otherwise compares against `placed`
/// textually first, then by [`std::path::Path::canonicalize`] so a symlinked or
/// `/private`-prefixed spelling of the SAME file is not reported as a mismatch.
/// A path that cannot be canonicalized (the plist points at a file that no
/// longer exists) and is textually different IS a mismatch — that is a daemon
/// launchd cannot start at all, which the operator needs told.
/// Test: `tests::classify_plist_target_maps_the_three_states`.
fn classify_plist_target(program: Option<&str>, placed: &std::path::Path) -> PlistTarget {
    let Some(program) = program else {
        return PlistTarget::Unverifiable;
    };
    let program = std::path::Path::new(program);
    if program == placed {
        return PlistTarget::Matches;
    }
    match (program.canonicalize(), placed.canonicalize()) {
        (Ok(a), Ok(b)) if a == b => PlistTarget::Matches,
        _ => PlistTarget::Elsewhere(program.to_path_buf()),
    }
}

/// Read the member's launchd plist and classify it against the placed binary.
///
/// Why: see [`PlistTarget`]. Reading the plist file directly (rather than
/// `launchctl print`) reuses `plist_bootstrap::extract_program_path`, the same
/// parser the supervisor downgrade guard uses, and keeps the decision half pure.
/// What: resolves the plist path, reads it, and hands
/// `ProgramArguments[0]` to [`classify_plist_target`]. Any missing/unreadable
/// step yields [`PlistTarget::Unverifiable`].
/// Test: the decision is [`classify_plist_target`]'s; this is the I/O shell.
fn plist_target_for(binary: &str, placed: &std::path::Path) -> PlistTarget {
    let Some(plist) = super::plist_label::plist_path_for(binary) else {
        return PlistTarget::Unverifiable;
    };
    let Ok(xml) = std::fs::read_to_string(&plist) else {
        return PlistTarget::Unverifiable;
    };
    classify_plist_target(
        super::plist_bootstrap::extract_program_path(&xml).as_deref(),
        placed,
    )
}

/// Apply every candidate upgrade, prebuilt-first with cargo fallback, restarting daemons.
///
/// Why: Prebuilt binaries upgrade in seconds without requiring a Rust toolchain;
/// the cargo path is the universal fallback for unsupported platforms and failures.
/// Daemons must restart via the connection-safe path after upgrade.
///
/// What: For each candidate, attempts a prebuilt download (Phase 2 / #1760):
/// - Non-daemons: `try_install_prebuilt` → fallback to `perform_upgrade` +
///   `verify_installed_binary_at_path`, then a PATH-shadow check (#3554).
/// - Daemons: `try_install_prebuilt` (updates the binary on disk) → fallback to
///   `upgrade_and_restart` (cargo install + connection-safe restart).
///
/// Renders a per-member narration line + a final component table. A genuine
/// shadow is surfaced via `narr.error` (not `info`), same as a real failure,
/// even though the member's binary-upgrade `ok` stays `true`.
///
/// Test: Side-effecting; the prebuilt routing and report shaping are tested via
/// `UpgradeReport` and `crate::download::tests`.
async fn apply_all(candidates: &[UpdateCandidate], json: bool) -> Vec<UpgradeOutcome> {
    let narr = narrator(json);
    let mut tracker = ComponentTracker::new(narr.output());
    let mut outcomes = Vec::with_capacity(candidates.len());
    // #3554: the real $PATH, resolved once, used by every non-daemon
    // candidate's shadow-detection check below (mirrors `install::install_all`).
    let path_env = std::env::var_os("PATH").unwrap_or_default();

    for c in candidates {
        let _ = narr.info(&format!("upgrading {} → {}", c.crate_name, c.latest));

        let result = upgrade_one(c, &path_env).await;

        match result {
            Ok(d) => {
                if !d.shadow_ok {
                    let _ = narr.error(&format!("{}: {}", c.crate_name, d.shadow_detail));
                }
                outcomes.push(UpgradeOutcome {
                    member: c.crate_name.clone(),
                    ok: true,
                    detail: d.detail,
                    shadow_ok: d.shadow_ok,
                    shadow_detail: d.shadow_detail,
                });
                tracker.add(Component::new(c.binary.clone(), 0));
            }
            Err(e) => {
                let _ = narr.error(&format!("{}: {e}", c.crate_name));
                outcomes.push(UpgradeOutcome {
                    member: c.crate_name.clone(),
                    ok: false,
                    detail: e.to_string(),
                    shadow_ok: true,
                    shadow_detail: String::new(),
                });
            }
        }
    }
    if !json {
        let _ = tracker.print();
    }
    outcomes
}

/// Upgrade a single candidate, prebuilt-first with cargo/restart fallback.
///
/// Why: Extracted from `apply_all` to keep the loop body readable and to allow
/// the `?` operator to propagate errors cleanly per-candidate.
///
/// What: Tries `try_install_prebuilt`. On success the binary is already on
/// disk, so BOTH branches health-gate that concrete path and neither runs
/// `cargo install`; a daemon then restarts through
/// [`super::lifecycle::restart_member`] (#4964). On fallback, runs
/// `upgrade_and_restart` (daemons) or `perform_upgrade` +
/// `verify_installed_binary_at_path` (non-daemons). The two non-daemon
/// branches ALSO run `shadow_check::detect` after the health gate passes
/// (#3554 review — this was missing from the initial fix: the health-gate
/// half landed for `tctl upgrade` but not the shadow-detection half, so a
/// host with `~/.cargo/bin/tm` shadowing `~/.local/bin/tm` got the right
/// version logged with zero warning that the shell still resolves the stale
/// binary). `path_env` is the real `$PATH`, threaded in from `apply_all` so
/// it is resolved once per `apply_all` call, not once per candidate.
///
/// The daemon branches skip `shadow_check::detect` because a daemon is started
/// by launchd from an absolute `ProgramArguments[0]`, not by `$PATH`
/// resolution — but that same fact is why the prebuilt daemon branch checks
/// [`plist_target_for`] before claiming a restart: `bootstrap` loads the plist
/// as written, so restarting activates whatever path it already names. The
/// FALLBACK daemon branch also keeps `upgrade_and_restart`'s name-based health
/// gate and its exit(1)-shaped restart step, which from `tctl` degrades to a
/// manual-restart hint — #4964 Phase 1 deliberately scoped the restart fix to
/// the prebuilt path, where the double-install lived.
///
/// Test: Side-effecting; covered indirectly. `UpgradeDetail`'s shadow-folding
/// is covered by `tests::applied_report_all_ok_reflects_shadow_failure`.
async fn upgrade_one(
    c: &UpdateCandidate,
    path_env: &std::ffi::OsStr,
) -> anyhow::Result<UpgradeDetail> {
    use crate::download::{self, Outcome};

    let install_dir = download::default_install_dir().unwrap_or_else(|| {
        let cargo_home = std::env::var("CARGO_HOME").unwrap_or_default();
        if cargo_home.is_empty() {
            dirs::home_dir()
                .map(|h| h.join(".cargo").join("bin"))
                .unwrap_or_else(|| std::path::PathBuf::from("/usr/local/bin"))
        } else {
            std::path::PathBuf::from(&cargo_home).join("bin")
        }
    });

    let outcome = download::try_install_prebuilt(&c.crate_name, &install_dir).await;

    match outcome {
        Outcome::Installed { paths, version } => {
            tracing::info!(crate_name = %c.crate_name, %version, "upgraded from prebuilt");
            // #3554: health-gate the CONCRETE just-placed binary — the exact
            // path `download::try_install_prebuilt` reports having written —
            // never a name re-resolved afterward (mirrors
            // `install::install_one`'s fix for the same bug class).
            // #4964: the daemon branch now takes this same concrete-path gate;
            // it used to health-gate by NAME inside `upgrade_and_restart`.
            let bin_path = paths
                .iter()
                .find(|p| p.file_name().and_then(|f| f.to_str()) == Some(c.binary.as_str()))
                .cloned()
                .unwrap_or_else(|| install_dir.join(&c.binary));
            trusty_common::update::verify_installed_binary_at_path(&bin_path).await?;
            match post_prebuilt_action(c.daemon) {
                // #4964: the binary is ALREADY on disk. This branch used to
                // call `trusty_common::update::upgrade_and_restart`, whose
                // first action is `cargo install <crate> --locked` — a full
                // from-source rebuild into a DIFFERENT directory, spawned
                // unconditionally, which also errored out the whole upgrade on
                // a machine with no Rust toolchain AFTER the prebuilt had
                // already landed. And its restart step is `exit(1)` gated on
                // launchd supervising the CURRENT process, so from tctl it
                // never restarted anything at all.
                PostPrebuiltAction::ActivateDaemon => {
                    // #4964: a restart only activates the new binary when the
                    // plist already points at it — `bootstrap` loads the plist
                    // as written and never re-renders it.
                    match plist_target_for(&c.binary, &bin_path) {
                        PlistTarget::Elsewhere(program) => Ok(UpgradeDetail::plist_elsewhere(
                            format!("upgraded to {version}"),
                            &bin_path,
                            &program,
                        )),
                        PlistTarget::Matches | PlistTarget::Unverifiable => {
                            let detail = super::lifecycle::restart_member(&c.binary, c.daemon)?;
                            Ok(UpgradeDetail::ok(format!(
                                "upgraded to {version}; {detail}"
                            )))
                        }
                    }
                }
                PostPrebuiltAction::ShadowCheck => {
                    let shadow =
                        shadow_check::detect(&c.binary, &bin_path, Some(&version), path_env).await;
                    Ok(UpgradeDetail::from_shadow(
                        format!("upgraded to {version}"),
                        shadow,
                    ))
                }
            }
        }
        Outcome::Fallback { reason } => {
            tracing::info!(crate_name = %c.crate_name, %reason, "prebuilt unavailable; using cargo install");
            // Verify cargo is available before attempting the fallback.
            which::which("cargo").map_err(|_| {
                anyhow::anyhow!(
                    "no Rust toolchain found on PATH (cargo not available); \
                     cannot fall back to `cargo install {}`",
                    c.crate_name
                )
            })?;
            if c.daemon {
                // #4964: unchanged on purpose. Here cargo IS the installer, so
                // the full `upgrade_and_restart` path is the right one; only
                // its restart step is inert from tctl (see this function's
                // doc). Fixing that is out of Phase 1's scope, which targets
                // the prebuilt branch where the double-install lived.
                trusty_common::update::upgrade_and_restart(&c.crate_name, &c.binary)
                    .await
                    .map(|hint| UpgradeDetail::ok(hint.unwrap_or_else(|| "restarted".to_owned())))
            } else {
                match trusty_common::update::perform_upgrade(&c.crate_name).await {
                    Ok(()) => {
                        // #3554: `cargo install` always lands in the cargo bin
                        // dir — resolve that CONCRETE destination directly
                        // rather than a name lookup.
                        let bin_path = cargo_bin_dir_for_upgrade()
                            .unwrap_or_else(|| install_dir.clone())
                            .join(&c.binary);
                        let reported =
                            trusty_common::update::verify_installed_binary_at_path(&bin_path)
                                .await?;
                        let reported_version =
                            super::update_engine::extract_version_from_line(&reported);
                        let shadow = shadow_check::detect(
                            &c.binary,
                            &bin_path,
                            reported_version.as_deref(),
                            path_env,
                        )
                        .await;
                        Ok(UpgradeDetail::from_shadow(
                            format!("upgraded to {}", c.latest),
                            shadow,
                        ))
                    }
                    Err(e) => Err(e),
                }
            }
        }
    }
}

/// Resolve the cargo binary install directory (#3554).
///
/// Why: `cargo install` honours `CARGO_HOME`, and the concrete-path health gate
/// must stay accurate under a custom one (e.g. CI).
/// What: #4964 — delegates to the ONE canonical resolver in `trusty-common`.
/// The local copy this replaced was the fourth transcription of the same rule.
fn cargo_bin_dir_for_upgrade() -> Option<std::path::PathBuf> {
    trusty_common::update::canonical_bin_dir()
}

/// Render the human-readable upgrade summary footer.
///
/// Why: Operators want a clear verdict after the confirm-then-apply flow.
/// What: Branches on the report status to print the right one-liner.
/// Test: Side-effect-only; the data is tested via `UpgradeReport`.
fn print_human(report: &UpgradeReport) {
    match report.status {
        "nothing_to_do" => println!("All stable-set tools are up to date."),
        "needs_confirmation" => eprintln!(
            "tctl upgrade: {} update(s) available but not applied — re-run on a terminal or pass --yes to confirm.",
            report.candidates.len()
        ),
        "declined" => eprintln!("tctl upgrade: aborted (no confirmation)."),
        "applied" => {
            let ok = report.members.iter().filter(|m| m.ok).count();
            println!("upgraded {}/{}", ok, report.members.len());
            for m in report.members.iter().filter(|m| !m.ok) {
                eprintln!("  failed: {} — {}", m.member, m.detail);
            }
            // #3554: a binary can upgrade cleanly (`ok: true`) while the
            // operator's shell still resolves a stale, PATH-shadowed copy —
            // surface that on the human path too, not just fold it silently
            // into the exit code.
            for m in report.members.iter().filter(|m| m.ok && !m.shadow_ok) {
                eprintln!("  {} — {}", m.member, m.shadow_detail);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
#[path = "upgrade_tests.rs"]
mod tests;
