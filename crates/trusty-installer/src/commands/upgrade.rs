//! `tctl upgrade` — confirm-then-apply upgrades, then restart daemons (#1316).
//!
//! Why: The mutating half of the update flow. The #1316 added requirement makes
//! the safety property explicit: present the available updates and apply them
//! ONLY after confirmation (`--yes` skips the prompt for automation). Daemons
//! are restarted after the new binary lands, instead of being left serving the
//! old process indefinitely.
//!
//! 🔴 What that restart does NOT yet guarantee (#4964, Phase 4 owns the fix):
//! the daemon comes back on the NEW binary only when the plist's
//! `ProgramArguments[0]` already points at the directory this upgrade wrote to.
//! `bootout`/`bootstrap` re-exec whatever path the plist names, and nothing on
//! this path rewrites it. Since #5777 (Phase 3) both branches write the ONE
//! canonical `$CARGO_HOME/bin`, so new plists cannot be baked from a second
//! directory — but a plist baked from `~/.local/bin` before the flip still
//! respawns that legacy copy, and only Phase 4's plist regeneration /
//! migration retires it. Until then, read "restarted" as exactly that and no
//! more on pre-flip hosts.
//!
//! What: Gathers candidates (`update_engine::check_candidates`); any failed
//! lookup stops the run before the prompt with "could not check" (#12474).
//! Otherwise runs the pure confirm-then-apply
//! gate (`decide_apply`), and — only on `Apply` — upgrades each member: prebuilt
//! download first, `cargo install` as the fallback, then a concrete-path health
//! gate, then (daemons only) a restart through the same launchd path `tctl
//! restart` uses. Progress rows render via `trusty-progress`. `--check` is a
//! read-only alias for `tctl updates`.
//!
//! #4964: the daemon branches used to call
//! `trusty_common::update::upgrade_and_restart`, which ran `cargo install`
//! even when the prebuilt had just been placed (writing the binary to two
//! directories in one command) and whose restart step could not restart
//! anything when the caller is `tctl`. See `upgrade_one`'s doc.
//!
//! Test: `upgrade_tests.rs` (the sibling `#[path]`-included `tests` module —
//! split out under the 500-SLOC production cap) covers the decision routing,
//! the JSON report shaping, and the #4964 restart plan; the actual `cargo
//! install` + restart path is side-effecting.

use serde::Serialize;
use tokio::runtime::Handle;
use trusty_progress::{Component, ComponentTracker};

use super::content_step::{CommandRunner, ContentStepOutcome, ProcessRunner};
use super::macos_signing::install_step::InstallSigner as Signer;
#[path = "upgrade_verify.rs"]
mod upgrade_verify;
use super::deployment_record::{finish, Finisher, Placement};
use super::progress_ui::{is_tty, narrator, prompt_yes_no};
use super::runtime::with_runtime;
use super::shadow_check;
use super::stable_set::select_members;
use super::update_engine::{
    check_candidates, decide_apply, ApplyDecision, ApplyInputs, CheckOutcome, LookupFailure,
    UpdateCandidate,
};
use crate::output::render_json;
use upgrade_verify::{placed_state_error, verify_applied};

/// One member's upgrade outcome for the report.
///
/// Why: Typed per-member result keeps machine output stable + testable.
/// What: `member` crate name; `ok` success; `detail` human note / error / hint.
/// `shadow_ok` / `shadow_detail` (#3554) mirror `install::InstallOutcome`'s
/// fields of the same name: `shadow_ok` is `false` ONLY when the
/// just-upgraded binary is provably shadowed on `$PATH` by a different,
/// stale copy (checked for the non-daemon branches of `upgrade_one`; the
/// daemon-restart path is deliberately out of scope — see `upgrade_one`'s
/// doc) — never a silent success.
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
    /// `false` ONLY when the just-upgraded binary is shadowed on `$PATH` by
    /// a different, stale copy (#3554); `true` when clear, not checked
    /// (daemon path), or not applicable (a binary-upgrade failure).
    pub shadow_ok: bool,
    /// Human note for the shadow-detection outcome (empty when `shadow_ok`).
    pub shadow_detail: String,
    /// #8642: the version installed before this run (`None` if absent).
    pub installed: Option<String>,
    /// #8642: the version the placed binary reports (`None` on failure).
    pub applied: Option<String>,
    /// #8642: on-disk size of the placed binary, in bytes (0 on failure).
    pub size_bytes: u64,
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
    /// `applied` | `declined` | `needs_confirmation` | `nothing_to_do` |
    /// `could_not_check` (#12474).
    pub status: &'static str,
    /// The candidates considered (always populated for transparency).
    pub candidates: Vec<UpdateCandidate>,
    /// Per-member outcomes (only populated when `status == "applied"`).
    pub members: Vec<UpgradeOutcome>,
    /// Whether every applied member succeeded (true when nothing was applied).
    pub all_ok: bool,
    /// #9396: the `tm content update` step run once trusty-mpm was upgraded;
    /// `None` when trusty-mpm was not placed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<ContentStepOutcome>,
    /// #10607: what the machine holds against what upgrade placed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deployment: Option<super::deployment_record::DeploymentAudit>,
    /// #12474: members whose crates.io lookup failed (`could_not_check`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<LookupFailure>,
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
            content: None,
            deployment: None,
            failures: Vec::new(),
        }
    }

    /// The candidates to offer, or a `could_not_check` report when any lookup
    /// failed (#12474).
    ///
    /// Why: a failed lookup read as "up to date"; and applying only the members
    /// that answered would move part of the set silently.
    /// What: no failures → `Ok(candidates)`; otherwise `Err` with both the
    /// candidates found and the failures, so nothing is prompted or applied.
    /// Test: `tests::a_failed_lookup_applies_nothing_and_exits_one`.
    fn plan(outcome: CheckOutcome) -> Result<Vec<UpdateCandidate>, Self> {
        if outcome.failures.is_empty() {
            return Ok(outcome.candidates);
        }
        let mut report = Self::non_applying("could_not_check", outcome.candidates);
        report.failures = outcome.failures;
        Err(report)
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
            content: None,
            deployment: None,
            failures: Vec::new(),
        }
    }

    /// Fold the deployment audit into this report (#10607).
    ///
    /// Why: an upgrade must not exit 0 over a deployed set it left stale or mixed.
    /// What: attaches `audit`; one that blocks an upgrade flips `all_ok`.
    /// Test: `tests::a_deployment_drift_after_an_upgrade_exits_non_zero`.
    fn with_deployment(mut self, audit: Option<super::deployment_record::DeploymentAudit>) -> Self {
        self.all_ok &= !audit.as_ref().is_some_and(|a| a.blocks_install());
        self.deployment = audit;
        self
    }

    /// Fold the content step's outcome into this report (#9396).
    ///
    /// Why: a failed `tm content update` leaves tm unable to compose a
    /// session, so the run exits non-zero; every member outcome stands.
    /// What: attaches `content`; a failed one flips `all_ok` to `false`.
    /// Test: `a_failed_content_update_after_an_upgrade_exits_non_zero`.
    fn with_content(mut self, content: Option<ContentStepOutcome>) -> Self {
        if content.as_ref().is_some_and(|c| !c.ok) {
            self.all_ok = false;
        }
        self.content = content;
        self
    }

    /// Process exit code per status.
    ///
    /// Why: Automation branches on this.
    /// What: `applied` → 0 if all_ok else 2; `needs_confirmation` → 3 (could not
    /// confirm — automation should pass `--yes`); `declined` → 4 (user said no);
    /// `nothing_to_do` → 0; `could_not_check` → 1 (#12474).
    /// Test: `tests::exit_codes_per_status`,
    /// `tests::a_failed_lookup_applies_nothing_and_exits_one`.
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
            "could_not_check" => 1,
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
/// Test: `run_check_is_readonly` (tests/upgrade_check_readonly.rs); the apply path is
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
        // #5805: this is the live self-exclusion path. trusty-installer IS in
        // `stable_set()` now, so a bare `tctl upgrade` replaces the running
        // binary by default and `--exclude-self` is the operator's opt-out —
        // where before membership it matched nothing and the flag was dead.
        // `is_control_plane` reads the shared `bin_resolve` table, so the
        // `tctl` alias is excluded by the same predicate rather than a second
        // hand-written name list.
        selected.retain(|m| !m.is_control_plane());
    }

    // Build ONE runtime for the whole command: candidate gathering and applying
    // share the same handle (no per-future runtime construction, no nested
    // runtime panic risk).
    let report = with_runtime(|handle| {
        // #12474: a failed lookup stops the run before any prompt or apply.
        match UpgradeReport::plan(handle.block_on(check_candidates(&selected))) {
            Ok(candidates) => resolve_and_apply(handle, candidates, yes, json),
            Err(report) => report,
        }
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
        report
            .deployment
            .iter()
            .for_each(super::deployment_record::print_human);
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
/// Test: `run_check_is_readonly`; the apply branch is side-effecting.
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
            let (outcomes, placed) = handle.block_on(apply_all(&candidates, json));
            let runner = ProcessRunner::fetch();
            applied_with_content(candidates, outcomes, &placed, &runner, json, &finish)
        }
    }
}

/// Each placed member with the version its outcome reports (#10607).
///
/// Test: `tests::placements_pair_each_placed_member_with_its_version`.
fn placements_of(
    outcomes: &[UpgradeOutcome],
    placed: &[(String, std::path::PathBuf)],
) -> Vec<Placement> {
    placed
        .iter()
        .filter_map(|(name, path)| {
            let outcome = outcomes.iter().find(|o| o.member == *name)?;
            Some(Placement::new(name, path, outcome.applied.as_deref()?))
        })
        .collect()
}

/// The applied report, the content step for what `placed` holds (#9396), then
/// the deployment record and audit (#10607).
///
/// Why: the step runs after every member's upgrade and daemon restart
/// finished; its failure only adds to the report, never undoes a member.
/// What: [`UpgradeReport::applied`], [`UpgradeReport::with_content`] over
/// [`super::content_step::run_content_steps`], then
/// [`UpgradeReport::with_deployment`] over `finish` with the audit on.
/// Test: `upgrade_of_trusty_mpm_runs_content_update`,
/// `a_failed_content_update_after_an_upgrade_exits_non_zero`,
/// `upgrade_fails_when_content_is_older_than_a_placed_binary`,
/// `upgrade_records_and_audits_what_it_placed_10607`.
fn applied_with_content(
    candidates: Vec<UpdateCandidate>,
    outcomes: Vec<UpgradeOutcome>,
    placed: &[(String, std::path::PathBuf)],
    runner: &dyn CommandRunner,
    json: bool,
    finish: &Finisher<'_>,
) -> UpgradeReport {
    // #10588: the update, then a check that the content serves each placed binary.
    let content = super::content_step::run_content_steps(placed, runner, json);
    // #10607: record what landed and compare the machine with it.
    let placements = placements_of(&outcomes, placed);
    UpgradeReport::applied(candidates, outcomes)
        .with_content(content)
        .with_deployment(finish(&placements, true))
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
    /// #8642: the version the placed binary reported.
    applied: String,
    /// #8642: the concrete path health-gated, for the size column.
    bin_path: std::path::PathBuf,
}

impl UpgradeDetail {
    /// A clean success with no shadow check performed or nothing found
    /// (the daemon-restart path; see `upgrade_one`'s doc for why that path
    /// does not run `shadow_check`).
    fn ok(detail: String, applied: String, bin_path: std::path::PathBuf) -> Self {
        Self {
            detail,
            shadow_ok: true,
            shadow_detail: String::new(),
            applied,
            bin_path,
        }
    }

    /// Fold a `shadow_check::detect_all` result into the detail: an empty list
    /// (clear) stays a plain success; any report flips `shadow_ok` to `false`
    /// and carries every actionable message.
    ///
    /// #5805: takes a LIST because the check now covers every binary the
    /// member places, not just its health-probe name — `tctl` and `tm` can be
    /// shadowed while the primary name is clear.
    fn from_shadows(ok: Self, shadows: Vec<shadow_check::ShadowReport>) -> Self {
        if shadows.is_empty() {
            return ok;
        }
        Self {
            shadow_ok: false,
            shadow_detail: shadows
                .iter()
                .map(|r| r.message())
                .collect::<Vec<_>>()
                .join(" | "),
            ..ok
        }
    }
}

/// Apply every candidate upgrade, prebuilt-first with cargo fallback, restarting daemons.
///
/// Why: Prebuilt binaries upgrade in seconds without requiring a Rust toolchain;
/// the cargo path is the universal fallback for unsupported platforms and failures.
/// Daemons must restart via the connection-safe path after upgrade.
///
/// What: For each candidate, attempts a prebuilt download (Phase 2 / #1760),
/// falling back to `perform_upgrade` (`cargo install`), then health-gates the
/// concrete path. Non-daemons additionally run a PATH-shadow check (#3554);
/// daemons are restarted via `restart_daemon_member` (#4964). Returns the
/// outcomes and each placed member's concrete binary path (#9396).
///
/// Renders a per-member narration line + a final component table. A genuine
/// shadow is surfaced via `narr.error` (not `info`), same as a real failure,
/// even though the member's binary-upgrade `ok` stays `true`.
///
/// Test: Side-effecting; the prebuilt routing and report shaping are tested via
/// `UpgradeReport` and `crate::download::tests`.
async fn apply_all(
    candidates: &[UpdateCandidate],
    json: bool,
) -> (Vec<UpgradeOutcome>, Vec<(String, std::path::PathBuf)>) {
    let narr = narrator(json);
    let mut tracker = ComponentTracker::new(narr.output());
    let mut outcomes = Vec::with_capacity(candidates.len());
    // #9396: what landed, for the content step after the loop.
    let mut placed = Vec::new();
    // #3554: the real $PATH, resolved once, used by every non-daemon
    // candidate's shadow-detection check below (mirrors `install::install_all`).
    let path_env = std::env::var_os("PATH").unwrap_or_default();
    // #11587: one identity probe per run; every placed binary signs before restart.
    let mut signer = Signer::probe();

    for c in candidates {
        let _ = narr.info(&format!("upgrading {} → {}", c.crate_name, c.latest));

        let result = upgrade_one(c, &path_env, &mut signer).await;

        match result {
            Ok(d) => {
                if !d.shadow_ok {
                    let _ = narr.error(&format!("{}: {}", c.crate_name, d.shadow_detail));
                }
                // #8642: the real size of the binary just placed, via the
                // same helper `tctl install` uses — not a hardcoded 0.
                let size_bytes = super::install::binary_size(&d.bin_path);
                placed.push((c.crate_name.clone(), d.bin_path.clone()));
                outcomes.push(UpgradeOutcome {
                    member: c.crate_name.clone(),
                    ok: true,
                    detail: d.detail,
                    shadow_ok: d.shadow_ok,
                    shadow_detail: d.shadow_detail,
                    installed: c.installed.clone(),
                    applied: Some(d.applied),
                    size_bytes,
                });
                tracker.add(Component::new(c.binary.clone(), size_bytes));
            }
            Err(e) => {
                let _ = narr.error(&format!("{}: {e}", c.crate_name));
                outcomes.push(UpgradeOutcome {
                    member: c.crate_name.clone(),
                    ok: false,
                    detail: e.to_string(),
                    shadow_ok: true,
                    shadow_detail: String::new(),
                    installed: c.installed.clone(),
                    applied: None,
                    size_bytes: 0,
                });
            }
        }
    }
    if !json {
        let _ = tracker.print();
    }
    (outcomes, placed)
}

/// Upgrade a single candidate, prebuilt-first with cargo/restart fallback.
///
/// Why: Extracted from `apply_all` to keep the loop body readable and to allow
/// the `?` operator to propagate errors cleanly per-candidate.
///
/// What: Tries `try_install_prebuilt`; on success the binary is on disk. On
/// fallback, runs `perform_upgrade` (`cargo install`). EITHER way the binary is
/// then health-gated at its CONCRETE path and, for a daemon member, activated
/// via [`restart_daemon_member`]. Non-daemon branches ALSO run
/// `shadow_check::detect` after the health gate passes (#3554 review — this was
/// missing from the initial fix: the health-gate half landed for `tctl upgrade`
/// but not the shadow-detection half, so a host with `~/.cargo/bin/tm`
/// shadowing `~/.local/bin/tm` got the right version logged with zero warning
/// that the shell still resolves the stale binary). `path_env` is the real
/// `$PATH`, threaded in from `apply_all` so it is resolved once per `apply_all`
/// call, not once per candidate.
///
/// 🔴 #4964 Phase 1 — this function no longer calls
/// `trusty_common::update::upgrade_and_restart`, on either daemon branch. Two
/// separate defects lived in that one call:
///
/// - **It double-installed.** On the prebuilt branch the binary was already on
///   disk in `install_dir`, and `upgrade_and_restart` then ran `cargo install
///   <crate> --locked` anyway, landing a second copy in `$CARGO_HOME/bin`. The
///   comment claiming that step was "a no-op if the binary is already current"
///   was wrong: `cargo install` skips only when Cargo's own `.crates2.json`
///   records that exact version, and the prebuilt path writes no cargo
///   metadata. Six of the seven stable-set members are daemons, so this fired
///   on nearly every upgrade — and on a machine with no Rust toolchain it
///   errored out AFTER the new binary had already landed.
/// - **It never restarted anything.** `upgrade_and_restart` restarts by calling
///   `std::process::exit(1)` and relying on launchd's `KeepAlive` to respawn
///   THE PROCESS THAT JUST EXITED. That is correct for its other callers
///   (`trusty-search upgrade`, `trusty-memory upgrade`, the two MCP `upgrade`
///   tools), which all run inside the supervised daemon. `tctl` is a terminal
///   process launchd has never heard of, so the supervision check returned
///   false every time and the function returned a manual-restart hint, which
///   `apply_all` reported as success. `tctl upgrade` has never restarted a
///   daemon member.
///
/// A "restart-only" variant of `upgrade_and_restart` would have fixed the first
/// defect and not the second, since `exit(1)` from `tctl` still restarts
/// nothing. The restart now goes through the same launchd path `tctl restart`
/// uses. `upgrade_and_restart` itself is unchanged and still serves its
/// in-daemon callers.
///
/// Test: `tests::applied_report_all_ok_reflects_shadow_failure` (shadow
/// folding), `tests::restart_plan_daemons_restart` and
/// `tests::no_installer_call_site_invokes_upgrade_and_restart` (the #4964
/// restart routing and the removed double-write) — all in `upgrade_tests.rs`.
/// This function itself is side-effecting and covered only indirectly.
async fn upgrade_one(
    c: &UpdateCandidate,
    path_env: &std::ffi::OsStr,
    signer: &mut Signer,
) -> anyhow::Result<UpgradeDetail> {
    use crate::download::{self, Outcome};

    // #5777: `default_install_dir()` IS the shared canonical cargo bin dir
    // now, so the old `.or_else(canonical_bin_dir)` second leg (which this
    // selector made unreachable) is gone rather than dead.
    let install_dir = download::default_install_dir()
        .unwrap_or_else(|| std::path::PathBuf::from("/usr/local/bin"));

    // #8642: the installed version is the floor — a prebuilt that would not
    // advance it falls back before anything is placed.
    let outcome = download::try_install_prebuilt_with_floor(
        &c.crate_name,
        &install_dir,
        c.installed.as_deref(),
    )
    .await;

    match outcome {
        Outcome::Installed { paths, version } => {
            tracing::info!(crate_name = %c.crate_name, %version, "upgraded from prebuilt");
            // #3554: health-gate the CONCRETE just-placed binary — the
            // exact path `download::try_install_prebuilt` reports having
            // written — never a name re-resolved afterward (mirrors
            // `install::install_one`'s fix for the same bug class). #4964
            // extends this to the daemon branch, which used to health-gate by
            // NAME inside `upgrade_and_restart`.
            let bin_path = paths
                .iter()
                .find(|p| p.file_name().and_then(|f| f.to_str()) == Some(c.binary.as_str()))
                .cloned()
                .unwrap_or_else(|| install_dir.join(&c.binary));
            // #6231: this process just wrote the file — retry an ETXTBSY exec.
            let reported = crate::download::fresh_exec::probe_fresh_binary(&bin_path).await?;
            // #8642: the placed binary must report the tag's version and advance.
            // #4964: no `cargo install` on this branch — only activation.
            let applied = verify_applied(c, Some(&version), &reported)
                .map_err(|e| placed_state_error(e, &bin_path, &reported))?;
            // #12470: the CLI alone is not a working trusty-summarizer.
            download::verify_companions(&c.crate_name, &bin_path).await?;
            finish_member(c, applied, bin_path, path_env, signer).await
        }
        // #5518: verification failed — abort this candidate instead of
        // upgrading it from source. `apply_all`'s Err arm already renders this
        // via `narr.error` and sets `ok: false`, so the mismatch reaches both
        // the terminal and the exit code.
        Outcome::ChecksumMismatch(mismatch) => Err(anyhow::Error::new(mismatch)),
        // #9974: binaries placed, cargo's launcher record not taken over.
        Outcome::CargoRecord(e) => Err(anyhow::Error::new(e)),
        // #10584: only `tctl install` passes the no-downgrade guard; terminal.
        Outcome::Refused(e) => Err(anyhow::Error::new(e)),
        Outcome::Fallback { reason, .. } => {
            tracing::info!(crate_name = %c.crate_name, %reason, "prebuilt unavailable; using cargo install");
            let cargo_step = async {
                // Verify cargo is available before attempting the fallback.
                which::which("cargo").map_err(|_| {
                    anyhow::anyhow!(
                        "no Rust toolchain found on PATH (cargo not available); \
                         cannot fall back to `cargo install {}`",
                        c.crate_name
                    )
                })?;
                // #9974: --force over a standalone trusty-embedderd-py launcher record.
                super::standalone_launcher::cargo_install(&c.crate_name, false).await
            };
            // #3554: `cargo install` always lands in the cargo bin dir —
            // resolve that CONCRETE destination directly rather than a name
            // lookup.
            let bin_path = trusty_common::bin_resolve::canonical_bin_dir()
                .unwrap_or_else(|| install_dir.clone())
                .join(&c.binary);
            let applied = upgrade_via_cargo(c, &bin_path, cargo_step).await?;
            finish_member(c, applied, bin_path, path_env, signer).await
        }
    }
}

/// The cargo-fallback branch of [`upgrade_one`]: run `cargo_step`, then check
/// the binary it placed at `bin_path`.
///
/// Why (#12470): the step is injected so a test can stand in a `cargo install`
/// that succeeds without running cargo.
/// What: awaits `cargo_step`, probes `bin_path` with `--version`, requires
/// that version to advance the install (#8642), then runs
/// [`crate::download::verify_companions`]. Returns the applied version.
/// Test: `tests::a_cli_only_cargo_fallback_fails_the_upgrade_naming_the_converter`.
async fn upgrade_via_cargo(
    c: &UpdateCandidate,
    bin_path: &std::path::Path,
    cargo_step: impl std::future::Future<Output = anyhow::Result<()>>,
) -> anyhow::Result<String> {
    cargo_step.await?;
    let reported = trusty_common::update::verify_installed_binary_at_path(bin_path).await?;
    // #8642: cargo could not advance it either → an error, not "ok".
    let applied = verify_applied(c, None, &reported)
        .map_err(|e| placed_state_error(e, bin_path, &reported))?;
    // #12470: `cargo install trusty-summarizer` builds the CLI only.
    crate::download::verify_companions(&c.crate_name, bin_path).await?;
    Ok(applied)
}

/// Activate (daemon) or shadow-check (non-daemon) a verified upgrade.
///
/// Why: both install branches of [`upgrade_one`] end the same way once the
/// placed binary has proved its version; one tail keeps them from drifting.
/// What: #11587: every binary the member places is signed first, through
/// `signer`; a failed sign is `Err` and restarts nothing. Then a daemon is
/// restarted via [`restart_daemon_member`] (#4964 — the
/// restart is new on the cargo branch too; it used to be a manual hint
/// reported as success); a non-daemon runs `shadow_check::detect_all` (#3554).
/// The detail names installed → applied and, when they differ, crates.io's
/// latest (#8642).
/// Test: `tests::upgrade_summary_names_installed_applied_and_latest`; the
/// restart and shadow probes are side-effecting.
async fn finish_member(
    c: &UpdateCandidate,
    applied: String,
    bin_path: std::path::PathBuf,
    path_env: &std::ffi::OsStr,
    signer: &mut Signer,
) -> anyhow::Result<UpgradeDetail> {
    let summary = upgrade_summary(c, &applied);
    // #11587: sign the placed binaries first; a failed sign restarts nothing.
    let binaries = trusty_common::bin_resolve::installed_binaries(&c.crate_name);
    let not_signed = |why: String| anyhow::anyhow!("{why}; {} was not restarted", c.binary);
    if c.daemon {
        let restarted = signer
            .sign_then_start(&bin_path, &binaries, || restart_daemon_member(c))
            .map_err(not_signed)??;
        let detail = format!("{summary}; {restarted}");
        return Ok(UpgradeDetail::ok(detail, applied, bin_path));
    }
    signer
        .sign_member(&bin_path, &binaries)
        .map_err(anyhow::Error::msg)?;
    let shadows = shadow_check::detect_all(&binaries, &bin_path, Some(&applied), path_env).await;
    let ok = UpgradeDetail::ok(summary, applied, bin_path);
    Ok(UpgradeDetail::from_shadows(ok, shadows))
}

/// The human summary of a verified upgrade (#8642).
///
/// Why: a prebuilt can advance the install yet lag crates.io (#6164); the
/// operator must see both numbers rather than a bare "upgraded".
/// What: `upgraded <installed> → <applied>`, plus `(crates.io latest <v>)`
/// when the applied version is not the latest.
/// Test: `tests::upgrade_summary_names_installed_applied_and_latest`.
fn upgrade_summary(c: &UpdateCandidate, applied: &str) -> String {
    let installed = c.installed.as_deref().unwrap_or("(absent)");
    let mut s = format!("upgraded {installed} → {applied}");
    if applied != c.latest {
        s.push_str(&format!(" (crates.io latest {})", c.latest));
    }
    s
}

/// Activate a just-placed daemon binary by restarting the member (#4964).
///
/// Why: placing a binary on disk does nothing to a running daemon — launchd
/// keeps the old process, and its plist keeps pointing wherever it pointed
/// before. Until this landed, `tctl upgrade` produced exactly that state and
/// reported success. Routing through [`super::lifecycle::restart_member`] means
/// upgrade and `tctl restart` share ONE restart implementation, so the
/// port-guard-then-`bootout`-then-`bootstrap` ordering (#4470) and the
/// `ExitTimeOut` drain window apply here for free. `launchctl kickstart -k` is
/// deliberately not used: it sends `SIGKILL` and drops in-flight requests.
///
/// What: dispatches on [`super::stable_set::manage_strategy_for`] — the same
/// rule `tctl start|stop|restart` uses — so a launchd member is booted out and
/// back in, and trusty-mpm (process-managed) goes through its own `restart`
/// subcommand. On a non-macOS host a launchd member has no supervisor to
/// restart, so the binary-upgrade is reported with a manual-restart note rather
/// than a spurious failure.
///
/// Test: `tests::restart_plan_*` pin the dispatch exhaustively; the
/// `launchctl`/subprocess calls themselves are side-effecting and are never
/// invoked from a unit test (doing so would bounce the host's live daemons).
fn restart_daemon_member(c: &UpdateCandidate) -> anyhow::Result<String> {
    match restart_plan(&c.binary, c.daemon, cfg!(target_os = "macos")) {
        RestartPlan::NoRestart(note) => Ok(note),
        RestartPlan::Restart(strategy) => super::lifecycle::restart_member(&c.binary, strategy),
        // #6290: not a restart — a member whose service is retired has its unit
        // CLEARED here, through the same `evict_retired_unit` the install pass
        // uses. Without this, `tctl upgrade` placed the new binary and left
        // `com.trusty.review` loaded, respawning a subcommand the new binary
        // answers with the retired-argv line, forever.
        RestartPlan::EvictRetired => evict_result(
            super::service_bootstrap::evict_retired_member(&c.binary),
            &c.binary,
        ),
    }
}

/// Turn a retired-unit eviction into an upgrade result (#6290).
///
/// Why: a unit that will not go down must FAIL the member's upgrade, not be
/// reported as a note — the whole point of the eviction is that nothing else on
/// the upgrade path will notice a unit still respawning.
/// What: maps a failing [`BootstrapAction`] to `Err`, anything else to its note.
/// Test: `tests::evict_result_failure_fails_the_upgrade`,
/// `tests::evict_result_success_is_a_note`.
fn evict_result(
    action: super::service_bootstrap::BootstrapAction,
    binary: &str,
) -> anyhow::Result<String> {
    if action.is_failure() {
        anyhow::bail!("{}", action.note(binary));
    }
    Ok(action.note(binary))
}

/// What restarting a just-upgraded member requires, decided without doing it.
///
/// Why: the side effect here bounces a live daemon, so the DECISION has to be
/// separable from the act or it cannot be tested at all — and "does an upgraded
/// daemon get restarted?" is the whole of #4964's Phase 1a. Pinning it as data
/// means a future edit that quietly drops the restart for some member class
/// fails a test instead of silently reproducing the defect.
/// What: [`RestartPlan::Restart`] carries the lifecycle strategy to apply;
/// [`RestartPlan::NoRestart`] carries the reason nothing is bounced.
/// Test: `tests::restart_plan_*`.
#[derive(Clone, Debug, PartialEq, Eq)]
enum RestartPlan {
    /// Bounce the member using this strategy.
    Restart(super::stable_set::ManageStrategy),
    /// Nothing to bounce; the payload is the human note for the report.
    NoRestart(String),
    /// #6290: the member's launchd service is RETIRED — evict its unit instead
    /// of restarting anything. There is no replacement to bring up.
    EvictRetired,
}

/// Decide how a just-upgraded member should be restarted.
///
/// Why: see [`RestartPlan`]. `macos` is a parameter rather than a `cfg!` read
/// so both platform answers are testable from either host.
/// What: a non-daemon needs no restart. trusty-mpm is process-managed
/// ([`ManageStrategy::OwnVerb`]) and restarts on any platform. Every other
/// daemon is launchd-managed, which exists only on macOS — elsewhere the binary
/// is upgraded and the operator is told to restart it, rather than the upgrade
/// being reported as failed for a supervisor the host does not have.
/// Test: `tests::restart_plan_daemons_restart`,
/// `tests::restart_plan_non_daemon_is_a_noop`,
/// `tests::restart_plan_launchd_member_off_macos_is_manual`,
/// `tests::upgrade_evicts_a_retired_members_unit`.
fn restart_plan(binary: &str, daemon: bool, macos: bool) -> RestartPlan {
    use super::stable_set::{manage_strategy_for, ManageStrategy};

    // #6290: checked BEFORE the strategy, because `manage_strategy_for` gives a
    // retired member `ManageStrategy::None` — correctly, it has no lifecycle —
    // which fell into the "not a daemon" no-op below and left the stale unit
    // loaded after every `tctl upgrade`. Keyed off RETIRED_SERVICES, so a member
    // retired later inherits this with no edit here.
    if super::service_bootstrap::member_has_retired_service(binary) {
        return RestartPlan::EvictRetired;
    }

    match manage_strategy_for(binary, daemon) {
        ManageStrategy::None => {
            RestartPlan::NoRestart("no restart needed (not a daemon)".to_owned())
        }
        // #11086: the same text `tctl restart` now prints off macOS.
        ManageStrategy::Launchd if !macos => {
            RestartPlan::NoRestart(super::lifecycle::manual_lifecycle_note("restart", binary))
        }
        strategy => RestartPlan::Restart(strategy),
    }
}

/// Render the human-readable upgrade summary footer.
///
/// Why: Operators want a clear verdict after the confirm-then-apply flow.
/// What: Branches on the report status to print the right one-liner.
/// Test: Side-effect-only; the data is tested via `UpgradeReport`.
fn print_human(report: &UpgradeReport) {
    match report.status {
        "nothing_to_do" => println!("All stable-set tools are up to date."),
        "could_not_check" => print!("{}", render_could_not_check(report)),
        "needs_confirmation" => eprintln!(
            "tctl upgrade: {} update(s) available but not applied — re-run on a terminal or pass --yes to confirm.",
            report.candidates.len()
        ),
        "declined" => eprintln!("tctl upgrade: aborted (no confirmation)."),
        "applied" => {
            // #8642: name what each member moved from and to, with its size.
            for m in report.members.iter().filter(|m| m.ok) {
                println!("  {}", member_line(m));
            }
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
            // #9396: the content step gates the exit code, so name it.
            if let Some(c) = report.content.as_ref().filter(|c| !c.ok) {
                eprintln!("  failed: content — {}", c.detail);
            }
        }
        _ => {}
    }
}

/// The `could_not_check` summary: updates found, the failed lookups, and that
/// nothing was applied (#12474).
/// Test: `tests::a_failed_lookup_applies_nothing_and_exits_one`.
fn render_could_not_check(report: &UpgradeReport) -> String {
    let mut out = String::new();
    if !report.candidates.is_empty() {
        out.push_str(&format!(
            "{} update(s) found, not applied:\n",
            report.candidates.len()
        ));
    }
    for c in &report.candidates {
        let installed = c.installed.as_deref().unwrap_or("(absent)");
        out.push_str(&format!(
            "  {} {} → {}\n",
            c.crate_name, installed, c.latest
        ));
    }
    out.push_str(&super::updates::render_failures(&report.failures));
    out.push_str("Nothing was applied. Re-run `tctl upgrade` once every lookup succeeds.\n");
    out
}

/// One applied member's human line: `<member>: <installed> → <applied> (<size>)`.
///
/// Why (#8642): the summary said only `upgraded 1/1`, which hid a no-op.
/// What: absent versions render as `(absent)` / `?`; size in MiB.
/// Test: `tests::member_line_shows_versions_and_size`.
fn member_line(m: &UpgradeOutcome) -> String {
    let mib = m.size_bytes as f64 / (1024.0 * 1024.0);
    format!(
        "{}: {} → {} ({mib:.2} MiB)",
        m.member,
        m.installed.as_deref().unwrap_or("(absent)"),
        m.applied.as_deref().unwrap_or("?"),
    )
}

#[cfg(test)]
#[path = "upgrade_tests.rs"]
mod tests;
