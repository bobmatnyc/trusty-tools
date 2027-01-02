//! Report/outcome types, `--dry-run` preview, and human-summary rendering
//! for `tctl install` — split out of `install.rs` to keep that file under
//! the 500-line production cap (CLAUDE.md / `scripts/check_line_cap.sh`);
//! mirrors the `commands/up/report.rs` split for the same command family.
//!
//! Why: `install.rs`'s core (`run`, `install_all`, `install_one`) and this
//! module's report-shaping/rendering are cohesive but separate concerns —
//! one drives the install, the other describes and prints its outcome.
//!
//! What: [`InstallOutcome`] / [`InstallReport`] are the real-install
//! `--json` envelope (with the graceful-degrade `required` derivation);
//! [`DryRunMember`] / [`DryRunReport`] mirror that shape for `--dry-run`;
//! [`plans_service_bootstrap`] / [`plans_mpm_supervisor_bootstrap`] are the
//! shared predicates both the dry-run preview and the real install use so
//! neither can drift from the other; [`print_dry_run`] and
//! [`print_human_summary`] are the human-readable renderers.
//!
//! Test: `install_tests.rs` (a sibling of `install.rs`, `use super::*;`)
//! covers this module's shaping and derivation logic directly.

use serde::Serialize;

use crate::commands::bundles::keywords_hint;
use crate::commands::content_step::{CommandRunner, ContentStepOutcome};
use crate::commands::dependency_graph::describe_added;
use crate::commands::progress_ui::narrator;
use crate::commands::stable_set::{ManageStrategy, StableMember, TransitiveSelection};
use crate::commands::verify_tail::VerifyTailReport;
use crate::output::render_json;

/// One member's install outcome for the `--json` report.
///
/// Why: A typed per-member result keeps the machine output stable and testable.
/// `service_ok` / `service_detail` were added after a review of #2566 found
/// that a genuine `service install` failure was reported ONLY via an info-level
/// narration line — `--json` output claimed `all_ok: true` / exit 0 even when
/// every daemon's launchd bootstrap had failed, which is precisely the failure
/// class #2557 existed because of (a broken daemon that LOOKS installed).
/// What: `member` is the crate name; `ok` whether the binary install +
/// health-gate succeeded; `detail` a human note (e.g. the error on binary
/// failure). `service_ok` is `true` when the post-install launchd service
/// bootstrap was not attempted (bootstrap disabled, non-service member, or a
/// plist already present — none of those are failures) OR when it ran and
/// succeeded; it is `false` ONLY when `service install` was attempted and
/// genuinely errored. `service_detail` carries the human note for whichever
/// case applied. `shadow_ok` / `shadow_detail` (#3554) are the analogous pair
/// for PATH-shadow detection: `shadow_ok` is `false` ONLY when the
/// just-installed binary is provably shadowed by a DIFFERENT, earlier-PATH
/// copy of the same name (see `super::shadow_check`) — a genuine "the new
/// version will not take effect" condition, never silently swallowed into a
/// reported success. `required` (graceful-degrade, demo-critical fix) mirrors
/// `StableMember::required`: an OPTIONAL member's failure is reported here
/// (`ok: false`) but never flips [`InstallReport::all_ok`] / the exit code;
/// its `service_ok: false` does (#13675).
/// Test: `tests::report_serialises`, `tests::report_all_ok_reflects_service_failure`,
/// `tests::report_all_ok_reflects_shadow_failure`,
/// `tests::report_all_ok_ignores_optional_failure`.
#[derive(Clone, Debug, Serialize)]
pub struct InstallOutcome {
    /// Crate name installed.
    pub member: String,
    /// Whether install + health-gate succeeded.
    pub ok: bool,
    /// Human detail / error message.
    pub detail: String,
    /// Whether the post-install service bootstrap succeeded or was not
    /// attempted (see field doc above for the false-only-on-genuine-failure
    /// contract).
    pub service_ok: bool,
    /// Human note for the service bootstrap outcome.
    pub service_detail: String,
    /// `false` ONLY when the just-installed binary is shadowed on `$PATH` by
    /// a different, stale copy (#3554); `true` when clear or not applicable.
    pub shadow_ok: bool,
    /// Human note for the shadow-detection outcome (the actionable
    /// `ShadowReport::message`, or empty when `shadow_ok`).
    pub shadow_detail: String,
    /// Whether this member is REQUIRED for a verified overall run (mirrors
    /// `StableMember::required`). Drives [`InstallReport::build`]'s `all_ok`
    /// derivation and the human summary's skip-vs-fail wording.
    pub required: bool,
    /// `false` ONLY when this member's prebuilt artifact failed SHA-256
    /// verification (#5518), or the install refused to replace a newer or
    /// unreadable installed build (#10584). Unlike every other field here, it is NOT filtered
    /// by `required`: an optional member's routine install failure is a
    /// graceful degrade, but an optional member's TAMPERED download is still a
    /// tampered download, and a run that exits 0 after seeing one has not
    /// reported it.
    pub integrity_ok: bool,
    /// #12262, #12278: `false` ONLY when the cargo fallback failed after the
    /// release list could not be fetched or a resolved release's archive was
    /// not. Like `integrity_ok` it is not filtered by `required`: neither is
    /// "no release published".
    pub release_ok: bool,
    /// #10042: selected only through a soft edge (an event producer's bus,
    /// `StableMember::soft`). Never gates the verdict.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub soft: bool,
}

impl InstallOutcome {
    /// Build the `service_ok = true`, empty-detail outcome for a member whose
    /// binary install failed (never reached the service-bootstrap step).
    ///
    /// Why: a binary-install failure and a service-bootstrap failure are
    /// distinct failure classes; a binary that never installed cannot have a
    /// "failed" service bootstrap — centralising this avoids a copy-pasted
    /// `service_ok: true, service_detail: String::new()` at every call site.
    /// What: returns `(true, "")`&nbsp;— not-applicable, not a failure.
    /// Test: exercised via `tests::report_all_ok` (binary failure alone still
    /// yields `all_ok == false` from `ok`, independent of this default).
    pub(super) fn service_not_attempted() -> (bool, String) {
        (true, String::new())
    }

    /// The outcome of a member whose install failed (#12278).
    ///
    /// Why: `install_all` decides from these fields whether the row is an
    /// error or an optional skip, and the report folds the same fields into
    /// the exit code, so both read one classification.
    /// What: `integrity_ok` from [`super::is_integrity_failure`]; `release_ok`
    /// is `false` when the error carries a
    /// [`crate::download::ArchiveUnavailable`] or a
    /// [`crate::download::ReleaseListUnavailable`]; `detail` is the full chain.
    /// Test: `tests::an_optional_member_missing_its_release_archive_fails_the_install`,
    /// `tests::a_release_list_403_fails_the_install_naming_it`.
    pub(super) fn failed(member: &str, required: bool, soft: bool, e: &anyhow::Error) -> Self {
        let (service_ok, service_detail) = Self::service_not_attempted();
        Self {
            member: member.to_owned(),
            ok: false,
            detail: format!("{e:#}"),
            service_ok,
            service_detail,
            shadow_ok: true,
            shadow_detail: String::new(),
            required,
            soft,
            integrity_ok: !super::is_integrity_failure(e),
            release_ok: e
                .downcast_ref::<crate::download::ArchiveUnavailable>()
                .is_none()
                && e.downcast_ref::<crate::download::ReleaseListUnavailable>()
                    .is_none(),
        }
    }

    /// Whether this failed row is an error rather than an optional skip.
    pub(super) fn is_hard_failure(&self) -> bool {
        self.required || !self.integrity_ok || !self.release_ok
    }
}

/// The aggregate install report.
///
/// Why: `--json` consumers want the whole rollup in one object with an overall
/// verdict; the human path renders the same data as a component table.
/// What: Holds per-member outcomes and the computed `all_ok`.
/// Test: `tests::report_serialises`, `tests::report_all_ok`,
/// `tests::report_all_ok_reflects_service_failure`.
#[derive(Clone, Debug, Serialize)]
pub struct InstallReport {
    /// Fixed command tag for JSON consumers.
    pub command: &'static str,
    /// Per-member install outcomes in install order.
    pub members: Vec<InstallOutcome>,
    /// Whether every GATING member installed AND every attempted service
    /// bootstrap on a gating member succeeded (see [`InstallOutcome`]'s
    /// field docs for what counts as a service failure) AND, when the verify
    /// tail ran, it reported verified.
    ///
    /// The gating set is the REQUIRED members when the selection has any —
    /// an OPTIONAL member's failure never flips this (graceful-degrade,
    /// demo-critical fix) — and EVERY selected member when it has none
    /// (#5806; see [`InstallReport::build`]).
    pub all_ok: bool,
    /// The post-install verify-tail result (#2560): `ensure` + health (with
    /// the #2498 kickstart retry). `None` when `--no-verify` skipped it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verify: Option<VerifyTailReport>,
    /// #9396: the `tm content update` step run once trusty-mpm landed;
    /// `None` when trusty-mpm was not placed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<ContentStepOutcome>,
    /// #12443: `tm install` then `tm fleet init --no-launch`, run after the
    /// content step; `None` when trusty-mpm was not placed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub architect_setup: Option<crate::commands::fleet_init_step::ArchitectSetupOutcome>,
    /// #12488: the `tm install` agent and skill deploy run after the content
    /// step; `None` when trusty-mpm was not placed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agents_skills: Option<ContentStepOutcome>,
    /// #12488: what tm's own deployment check (`tm validate`) found after the
    /// deploy; `None` when trusty-mpm was not placed or the check passed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tm_deployment: Option<crate::commands::deployment_record::DriftFinding>,
    /// #12893: each settings file `tm validate --repair` wrote, read back from
    /// disk; empty when no repair ran or it did not pass.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tm_repair: Vec<String>,
    /// #12893: set when the repair passed but wrote no file the read-back
    /// checks; it names those locations and is never a write line.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tm_repair_not_read_back: Option<String>,
    /// #10607: what the machine holds against what install placed; `None` when
    /// `--no-verify` skipped the audit and the record was written.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deployment: Option<crate::commands::deployment_record::DeploymentAudit>,
    /// #11587: one entry per installed trusty binary the sign step checked;
    /// empty (and omitted) off macOS.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub signing: Vec<crate::commands::macos_signing::install_step::BinarySigning>,
    /// #14979: the command that connects Chrome, once the browser is ready.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connect_browser: Option<&'static str>,
}

impl InstallReport {
    /// Build a report from per-member outcomes.
    ///
    /// Why: Centralises the `all_ok` derivation so the exit code and JSON agree,
    /// and so the report cannot claim success while a genuine service-bootstrap
    /// failure occurred (#2566 review finding) OR a genuine PATH-shadow
    /// condition (#3554) leaves the just-installed binary unreachable from a
    /// plain shell invocation — both are "looks installed, actually not
    /// live" failures the report must never paper over.
    /// What: Sets `command = "install"`, `verify = None`, and
    /// `all_ok = every REQUIRED outcome has ok == true AND service_ok == true
    /// AND shadow_ok == true` (graceful-degrade, demo-critical fix: an
    /// OPTIONAL member is excluded from this check entirely — its failure is
    /// visible in `members` but never fails the run).
    /// #5806 — the graceful-degrade filter used to fail OPEN on an
    /// all-OPTIONAL selection. `filter(required).all(…)` over an empty
    /// iterator is vacuously `true`, so `tctl install tga` reported
    /// `all_ok: true` and exit 0 when tga's install had genuinely failed —
    /// nothing installed, success reported. Adding trusty-installer (also
    /// OPTIONAL) would have made `tctl install trusty-installer` a fourth way
    /// in. The rule now lives once, in
    /// [`crate::commands::stable_set::required_gate`], because the verify
    /// tail wrote the same expression and kept failing open after this one was
    /// fixed.
    ///
    /// An EMPTY member list is `all_ok: false`. `run` returns early on an empty
    /// selection so nothing reaches here today, but "installed nothing" is not
    /// evidence of a successful install, and the vacuous `.all()` that made it
    /// `true` is the same shape being fixed one line up.
    ///
    /// #5518: `integrity_ok` is folded in across ALL members, required or not,
    /// outside the gating split. That split is a graceful-degrade rule for
    /// "this component did not install"; a failed checksum is not that, and
    /// letting an optional member's tampered artifact exit 0 would leave the
    /// signal unreported.
    ///
    /// #13675: `service_ok` is folded in the same way across every non-soft
    /// member. An optional member that installed but whose service step left
    /// the service on the old binary (the trusty-browser broker) is not
    /// "did not install"; `tctl upgrade` exits 2 for it, and so does this.
    ///
    /// Test: `tests::report_all_ok`, `tests::report_all_ok_reflects_service_failure`,
    /// `tests::report_all_ok_reflects_shadow_failure`,
    /// `tests::report_all_ok_ignores_optional_failure`,
    /// `tests::all_optional_selection_does_not_fail_open`,
    /// `tests::lone_optional_installer_failure_exits_nonzero`,
    /// `tests::empty_report_is_not_all_ok`,
    /// `tests::report_all_ok_reflects_an_optional_members_checksum_mismatch`,
    /// `tests::an_optional_browser_left_on_the_old_binary_fails_the_install_13675`.
    pub(super) fn build(members: Vec<InstallOutcome>) -> Self {
        let all_ok = !members.is_empty()
            // #10042: a producer's soft bus never gates the run.
            && crate::commands::stable_set::required_gate(
                &members,
                |m| m.required,
                |m| m.soft,
                |m| m.ok && m.service_ok && m.shadow_ok,
            )
            // #12262, #12278: an unusable release fails the run too.
            && members.iter().all(|m| m.integrity_ok && m.release_ok)
            // #13675: so does a service step that left a member's service on
            // the old binary, optional or not, as `tctl upgrade` exits 2 for it.
            && members.iter().all(|m| m.soft || m.service_ok);
        Self {
            command: "install",
            members,
            all_ok,
            verify: None,
            content: None,
            architect_setup: None,
            agents_skills: None,
            tm_deployment: None,
            tm_repair: Vec::new(),
            tm_repair_not_read_back: None,
            deployment: None,
            signing: Vec::new(),
            connect_browser: None,
        }
    }

    /// Fold the install sign step's outcomes into this report (#11587).
    ///
    /// Why: a binary the step failed to sign with a configured identity
    /// re-prompts for Keychain access after every upgrade, so the run must not
    /// exit 0 over it; the binaries stay placed, as for the content step. A
    /// host with no identity configured is a supported install and only warns.
    /// What: attaches `signing`; any `Failed` outcome flips `all_ok`.
    /// Test: `a_failed_signing_flips_all_ok_but_no_identity_does_not`.
    pub(super) fn with_signing(
        mut self,
        signing: Vec<crate::commands::macos_signing::install_step::BinarySigning>,
    ) -> Self {
        use crate::commands::macos_signing::install_step::SignStatus;
        if signing.iter().any(|s| s.status == SignStatus::Failed) {
            self.all_ok = false;
        }
        self.signing = signing;
        self
    }

    /// Fold the deployment audit into this report (#10607).
    ///
    /// Why: an install must not exit 0 over a deployed set it left stale or mixed.
    /// What: attaches `audit`; one that blocks an install flips `all_ok`.
    /// #12488: [`Self::tm_deployment`] is folded into `audit`, so the tail
    /// never reads `clean` while `tm doctor`'s `deployment` row fails.
    /// Test: `tests::a_deployment_drift_flips_all_ok`,
    /// `a_real_tm_deployment_gap_is_never_reported_clean_12488`.
    pub(super) fn with_deployment(
        mut self,
        audit: Option<crate::commands::deployment_record::DeploymentAudit>,
    ) -> Self {
        // #12488: one verdict over tctl's binary audit and tm's own check.
        let audit = match (audit, &self.tm_deployment) {
            (Some(audit), Some(finding)) => Some(audit.with_finding(finding.clone())),
            (audit, _) => audit,
        };
        if audit.as_ref().is_some_and(|a| a.blocks_install()) {
            self.all_ok = false;
        }
        self.deployment = audit;
        self
    }

    /// Records what the install placed and folds the audit in (#10607).
    ///
    /// Why: the seam `tctl install` calls, so removing the record-and-audit
    /// step fails a test rather than shipping an install that never compares.
    /// What: runs `finish` over `placements`, auditing unless `no_verify`, then
    /// [`Self::with_deployment`].
    /// Test: `tests::install_records_and_audits_what_it_placed_10607`.
    pub(super) fn finish_deployment(
        self,
        placements: &[crate::commands::deployment_record::Placement],
        no_verify: bool,
        finish: &crate::commands::deployment_record::Finisher<'_>,
    ) -> Self {
        self.with_deployment(finish(placements, !no_verify))
    }

    /// Fold the content step's outcome into this report (#9396).
    ///
    /// Why: a failed `tm content update` leaves tm unable to compose a
    /// session, so the run must not exit 0 — yet the binaries stay placed
    /// and every member's own outcome stands; nothing is rolled back.
    /// What: attaches `content`; a failed one flips `all_ok` to `false`.
    /// Test: `a_failed_content_update_keeps_the_install_and_exits_non_zero`.
    pub(super) fn with_content(mut self, content: Option<ContentStepOutcome>) -> Self {
        if content.as_ref().is_some_and(|c| !c.ok) {
            self.all_ok = false;
        }
        self.content = content;
        self
    }

    /// Fold the Architect setup step's outcome into this report (#12443).
    ///
    /// Why: a failed `tm install` or `tm fleet init` leaves no Architect to hand
    /// off to, so the run must not exit 0; the binaries stay placed.
    /// What: attaches `setup`; one that is not `ok` flips `all_ok`. A WARN is `ok`.
    /// Test: `a_failed_architect_setup_keeps_the_install_and_exits_non_zero`,
    /// `an_architect_setup_warn_does_not_fail_the_install`.
    pub(super) fn with_architect_setup(
        mut self,
        setup: Option<crate::commands::fleet_init_step::ArchitectSetupOutcome>,
    ) -> Self {
        if setup.as_ref().is_some_and(|s| !s.ok) {
            self.all_ok = false;
        }
        self.architect_setup = setup;
        self
    }

    /// Fold the agent and skill deploy's outcome into this report (#12488).
    ///
    /// Why: without deployed agents and skills `tm doctor` fails four rows, so
    /// the run must not exit 0 over a failed or skipped deploy.
    /// What: attaches `agents_skills`; a failed one flips `all_ok` to `false`.
    /// Test: `a_failed_agent_skill_deploy_keeps_the_install_and_exits_non_zero_12488`.
    pub(super) fn with_agents_skills(mut self, deploy: Option<ContentStepOutcome>) -> Self {
        if deploy.as_ref().is_some_and(|d| !d.ok) {
            self.all_ok = false;
        }
        self.agents_skills = deploy;
        self
    }

    /// Fold tm's own deployment check into this report (#12488).
    ///
    /// Why: `--no-verify` skips the audit, and the run must still not exit 0
    /// over a deployment tm's check failed or could not run.
    /// What: attaches `finding`; any finding flips `all_ok`.
    /// Test: `a_real_tm_deployment_gap_is_never_reported_clean_12488`.
    pub(super) fn with_tm_deployment(
        mut self,
        finding: Option<crate::commands::deployment_record::DriftFinding>,
    ) -> Self {
        if finding.is_some() {
            self.all_ok = false;
        }
        self.tm_deployment = finding;
        self
    }

    /// Fold the post-install verify-tail result into this report (#2560).
    ///
    /// Why: `--json` consumers must see ONE object whose `all_ok` (and hence
    /// exit code) already reflects the verify-tail outcome — a caller must
    /// never read `all_ok: true` while the verify tail reported an unhealthy
    /// stack (the exact "looks installed, actually broken" class #2557 /
    /// #2498 existed because of).
    /// What: attaches `verify`; if it reports `!verified`, flips `all_ok` to
    /// `false` (binary + service success alone does not override a verify
    /// failure).
    /// Test: `tests::with_verify_failure_flips_all_ok`,
    /// `tests::with_verify_success_preserves_all_ok`.
    pub(super) fn with_verify(mut self, verify: VerifyTailReport) -> Self {
        if !verify.verified {
            self.all_ok = false;
        }
        self.verify = Some(verify);
        self
    }

    /// Process exit code: 0 when all installed, 2 when any failed.
    ///
    /// Why: A boot/automation script branches on this.
    /// What: `0` if `all_ok`, else `2` (partial/total failure — stack degraded).
    /// Test: `tests::exit_code_reflects_all_ok`.
    pub(super) fn exit_code(&self) -> i32 {
        if self.all_ok {
            0
        } else {
            2
        }
    }
}

/// One member's planned (not-yet-applied) install action for `--dry-run`.
///
/// Why: `--dry-run` (#2112) must show the operator the exact blast radius —
/// what `tctl install` would do — without doing it; a typed row keeps that
/// preview consistent with the real [`InstallOutcome`] shape it stands in for.
/// What: `member` / `binary` mirror [`StableMember`]; `service_bootstrap` is
/// `true` when a launchd `service install` would be attempted for this member
/// (service bootstrap enabled AND the member is [`ManageStrategy::Launchd`]).
/// Test: `tests::dry_run_report_shape`.
#[derive(Clone, Debug, Serialize)]
pub struct DryRunMember {
    /// Crate name that would be installed.
    pub member: String,
    /// Binary name that would land on PATH (the one probed for health).
    pub binary: String,
    /// EVERY binary this member would place, from the shared
    /// `trusty_common::bin_resolve` table (#5805).
    ///
    /// Why: `binary` names one file, but trusty-installer places
    /// `trusty-installer` AND `tctl`, trusty-mpm places `tm` AND `trusty-mpm`,
    /// and trusty-search places `trusty-search` AND `trusty-embedderd`. A
    /// preview that lists one of two is a preview that under-reports the blast
    /// radius on the exact members where it matters most.
    pub binaries: Vec<String>,
    /// Whether a post-install launchd service bootstrap would be attempted.
    pub service_bootstrap: bool,
}

/// The `--dry-run` preview report (#2112).
///
/// Why: Mirrors [`InstallReport`]'s shape (`command`, per-member rows) so
/// `--json` consumers get a familiar, stable envelope, with `dry_run: true`
/// as the discriminator instead of an `all_ok` verdict (nothing was applied).
/// What: `members` lists every member that WOULD be installed, in install
/// order; `service_bootstrap_enabled` is the resolved `--no-service` /
/// `TCTL_NO_SERVICE_BOOTSTRAP` state applied to the preview.
/// Test: `tests::dry_run_report_shape`.
#[derive(Clone, Debug, Serialize)]
pub struct DryRunReport {
    /// Fixed command tag for JSON consumers.
    pub command: &'static str,
    /// Always `true` — discriminates this envelope from [`InstallReport`].
    pub dry_run: bool,
    /// Members that would be installed, in install order.
    pub members: Vec<DryRunMember>,
    /// Whether the post-install service bootstrap step is enabled.
    pub service_bootstrap_enabled: bool,
    /// The directory every binary above would be written to (#5805).
    ///
    /// Why: the preview claimed to show the blast radius but never named the
    /// destination, so an operator could not tell whether an install would
    /// land in the canonical `$CARGO_HOME/bin` (#5777) or somewhere a stale
    /// copy earlier on PATH would keep shadowing. It comes from
    /// [`crate::download::install_dir_or_fallback`] — the same call
    /// `install_one` makes — so the preview cannot name a directory the
    /// install would not use.
    pub install_dir: String,
    /// #9396: the `tm content update` the install would run once trusty-mpm
    /// lands; `None` when trusty-mpm is not selected. Reported, never run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_update: Option<String>,
    /// #12443: the Architect setup the install would run after the content
    /// step; `None` when trusty-mpm is not selected. Reported, never run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub architect_setup: Option<String>,
    /// #12488: the `tm install` agent and skill deploy the install would run
    /// after the content step; `None` when trusty-mpm is not selected.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agents_skills_deploy: Option<String>,
}

/// Whether an install (real or previewed) would attempt a launchd service
/// bootstrap for `m`.
///
/// Why: The `--dry-run` preview (`build_dry_run_report`) and the real install
/// loop (`install_all`) must never drift on this decision — a preview that
/// disagrees with reality is worse than no preview at all. A single shared
/// predicate is the only way to guarantee that.
/// What: `true` when the post-install service-bootstrap step is enabled AND `m`
/// either is a [`ManageStrategy::Launchd`]-managed member (there is a unit to
/// install) or has a RETIRED service (there is a unit to EVICT).
/// Test: `tests::dry_run_report_shape` (via `build_dry_run_report`);
/// `plans_service_bootstrap_visits_a_retired_member`; `install_all`'s use is
/// exercised indirectly by the (side-effecting) install path.
///
/// #6290: the retired half is not decoration. `manage_strategy_for` gives a
/// retired member [`ManageStrategy::None`] — correctly, it has no lifecycle to
/// control — so a Launchd-only predicate skipped it entirely and
/// `bootstrap_one`'s eviction branch never ran in production. The unit stayed
/// loaded on every host, respawning a subcommand the binary no longer has.
/// Keyed off the retired-service registry rather than a member name, so a
/// member retired later inherits this with no edit here.
pub(super) fn plans_service_bootstrap(m: &StableMember, service_enabled: bool) -> bool {
    service_enabled
        && (m.manage == ManageStrategy::Launchd
            || crate::commands::service_bootstrap::member_has_retired_service(&m.binary))
}

/// Whether an install would attempt the trusty-mpm launchd SUPERVISOR
/// bootstrap for `m` (#3527).
///
/// Why: `install_mpm_supervisor()` used to run UNCONDITIONALLY whenever
/// trusty-mpm installed — the one member exempt from the #2556
/// `plans_service_bootstrap` opt-out, because trusty-mpm's
/// [`ManageStrategy::OwnVerb`] makes that Launchd-only predicate always return
/// `false` for it regardless of `service_enabled`. This mirrors
/// `plans_service_bootstrap`'s *intent* (respect `--no-service` /
/// `TCTL_NO_SERVICE_BOOTSTRAP`) for the supervisor specifically, so trusty-mpm
/// is no longer the one member that ignores the opt-out.
/// What: `true` iff `service_enabled` AND `m.crate_name == "trusty-mpm"`.
/// Test: `tests::plans_mpm_supervisor_bootstrap_respects_flag`.
pub(super) fn plans_mpm_supervisor_bootstrap(m: &StableMember, service_enabled: bool) -> bool {
    service_enabled && m.crate_name == "trusty-mpm"
}

/// Build the `--dry-run` preview report from the resolved member set.
///
/// Why: Extracted so the report's shaping is unit-testable without stdout.
/// What: Maps each [`StableMember`] to a [`DryRunMember`], computing
/// `service_bootstrap` via the shared [`plans_service_bootstrap`] predicate so
/// the preview can never drift from what `install_all` actually does, and
/// listing every binary the member places via [`StableMember::binaries`].
/// `install_dir` is passed in rather than resolved here so the shaping stays
/// pure and the caller uses the SAME resolution `install_one` does (#5805).
/// Test: `tests::dry_run_report_shape`,
/// `tests::dry_run_names_the_canonical_install_dir`,
/// `tests::dry_run_lists_both_installer_binaries`.
pub(super) fn build_dry_run_report(
    selected: &[StableMember],
    service_enabled: bool,
    install_dir: &std::path::Path,
) -> DryRunReport {
    let members = selected
        .iter()
        .map(|m| DryRunMember {
            member: m.crate_name.clone(),
            binary: m.binary.clone(),
            binaries: m.binaries(),
            service_bootstrap: plans_service_bootstrap(m, service_enabled),
        })
        .collect();
    DryRunReport {
        command: "install",
        dry_run: true,
        members,
        service_bootstrap_enabled: service_enabled,
        install_dir: install_dir.display().to_string(),
        content_update: crate::commands::content_step::dry_run_command(
            selected.iter().map(|m| m.crate_name.as_str()),
            install_dir,
        ),
        // #12443: `--no-service` skips the Architect setup, so the preview does.
        architect_setup: crate::commands::fleet_init_step::dry_run_command(
            selected.iter().map(|m| m.crate_name.as_str()),
            install_dir,
        )
        .filter(|_| service_enabled),
        agents_skills_deploy: crate::commands::agent_skill_step::dry_run_command(
            selected.iter().map(|m| m.crate_name.as_str()),
            install_dir,
        ),
    }
}

/// Print the `--dry-run` preview and return the process exit code.
///
/// Why: A dry run never fails on its own account — it only reports what WOULD
/// happen; a resolution error (unknown member) is caught earlier in `run`.
/// What: resolves the install destination exactly as `install_one` does
/// ([`crate::download::install_dir_or_fallback`], #5805), then `--json` emits
/// [`DryRunReport`] via `render_json`; otherwise prints a human blast-radius
/// summary matching the wording the confirmation prompt used, naming the
/// destination directory and, per member, every binary it would place there.
/// Returns `0` unless the `--json` write itself fails, in which case `1`
/// (mirrors the real install path's failed-JSON-write handling below).
/// Test: Side-effect-only (stdout); the data it prints is covered by
/// `tests::dry_run_report_shape`,
/// `tests::dry_run_names_the_canonical_install_dir`.
pub(super) fn print_dry_run(selected: &[StableMember], service_enabled: bool, json: bool) -> i32 {
    let install_dir = crate::download::install_dir_or_fallback();
    let report = build_dry_run_report(selected, service_enabled, &install_dir);
    if json {
        if render_json(&report).is_err() {
            eprintln!("tctl install: failed to write JSON output");
            return 1;
        }
        return 0;
    }
    let names: Vec<&str> = report.members.iter().map(|m| m.member.as_str()).collect();
    eprintln!(
        "tctl install: DRY RUN — would install {} tool(s): {}",
        report.members.len(),
        names.join(", ")
    );
    eprintln!("tctl install: destination: {}", report.install_dir);
    for m in &report.members {
        let svc = if m.service_bootstrap {
            "would bootstrap launchd service"
        } else {
            "no service bootstrap"
        };
        // #5805: every binary, not just the health-probe one — trusty-installer
        // places `trusty-installer` AND `tctl`.
        eprintln!(
            "tctl install:   {} -> {} ({svc})",
            m.member,
            m.binaries.join(", ")
        );
    }
    if let Some(cmd) = &report.content_update {
        eprintln!("tctl install:   then: {cmd} (instructional content; not run)");
    }
    if let Some(cmd) = &report.architect_setup {
        eprintln!("tctl install:   then: {cmd} (Architect setup, no launch; not run)");
    }
    if let Some(cmd) = &report.agents_skills_deploy {
        eprintln!("tctl install:   then: {cmd} (agents and skills; not run)");
    }
    eprintln!("tctl install: dry run complete — no changes made.");
    0
}

/// The human summary footer's content, before it reaches stdout.
///
/// Why (#5806): the footer used to be computed inline inside a function that
/// only printed, so nothing could assert it agreed with the exit code — and it
/// did not. Splitting the shaping out is what makes the agreement testable.
/// What: `headline` is the one-line count; `errors` are failures the exit code
/// gates on; `skipped` are non-gating optional gaps.
/// Test: `tests::summary_lines_match_the_gating_set`,
/// `tests::all_optional_failure_summary_does_not_read_as_success`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SummaryLines {
    /// `installed N/M …` — counted over the gating set.
    pub headline: String,
    /// Error-level lines: a gating member that failed to install, or installed
    /// and then failed its service bootstrap.
    pub errors: Vec<String>,
    /// Info-level lines: an OPTIONAL member's failure that does not gate.
    pub skipped: Vec<String>,
}

/// Shape the human summary from the SAME gating set [`InstallReport::build`]
/// derives `all_ok` from.
///
/// Why (#5806): the machine verdict was fixed and the human one was not. For an
/// all-optional selection that failed, this printed `installed 0/0 required
/// component(s)`, an info-level "skipped", and a green `VERIFIED` — while
/// `build` exited 2. Two channels describing one run must not disagree, so both
/// now read the SAME partition —
/// [`crate::commands::stable_set::gating_split`]: REQUIRED members when the
/// selection has any, every selected member when it has none. `build` folds
/// [`crate::commands::stable_set::required_gate`] over that split; this
/// function reports over it.
///
/// What: counts and reports failures over the gating set; only members OUTSIDE
/// it degrade to an informational "skipped". The headline says "required" only
/// when the gating set genuinely is the required subset — with no required
/// member, `0/0 required` was itself misleading.
///
/// #5518: a non-gating member that failed VERIFICATION is the one exception to
/// that degrade. It is reported as an error, because `build` fails the run for
/// it and because "skipped (no prebuilt for this platform)" is the exact
/// wording a tamper signal must never wear.
///
/// # Postconditions
/// - Over a non-empty selection, `errors` is empty iff every gating member
///   installed, bootstrapped and is unshadowed AND every member passed
///   verification AND (#13675) every non-soft member's service step held —
///   the same verdict [`InstallReport::all_ok`] reaches before
///   the verify tail folds in. `build(vec![])` is the one deliberate exception:
///   no member can fail, so `errors` is empty while `all_ok` is `false`
///   ("installed nothing" is not a success).
/// - A member never appears in both `errors` and `skipped`.
///
/// Test: `tests::summary_lines_match_the_gating_set`,
/// `tests::all_optional_failure_summary_does_not_read_as_success`,
/// `tests::summary_errors_agree_with_all_ok_across_selection_shapes`,
/// `tests::an_optional_members_checksum_mismatch_is_never_summarised_as_skipped`,
/// `tests::an_optional_browser_left_on_the_old_binary_fails_the_install_13675`.
pub(super) fn summary_lines(report: &InstallReport) -> SummaryLines {
    // #5806: read the partition, never re-derive it — `build` above folds
    // `required_gate` over the same split, and the two channels drifting apart
    // is the defect this whole change exists to close.
    let split =
        crate::commands::stable_set::gating_split(&report.members, |m| m.required, |m| m.soft);
    let gating = &split.gating;
    let gating_ok = gating.iter().filter(|m| m.ok).count();
    let noun = if split.any_required {
        "required"
    } else {
        "selected"
    };

    let mut errors: Vec<String> = gating
        .iter()
        .filter(|m| !m.ok)
        .map(|m| format!("{}: {}", m.member, m.detail))
        .collect();
    // #2566 review: a binary can install cleanly (`ok: true`) while its service
    // bootstrap genuinely failed — surface that on the human path too, not just
    // fold it silently into the exit code. Gating members only: `all_ok`
    // likewise ignores a non-gating member's service failure.
    errors.extend(
        gating
            .iter()
            .filter(|m| m.ok && !m.service_ok)
            .map(|m| format!("{}: {}", m.member, m.service_detail)),
    );
    // #5812: the last `all_ok` input the footer left out. A gating member with
    // `ok && service_ok && !shadow_ok` gave `all_ok: false` and exit 2 under a
    // footer reading `installed 1/1 required component(s)` with no error line.
    // `install_one` already logs the shadow when it detects it, but a footer
    // that omits what the exit code gates on is the same two-channel
    // disagreement #5806 closed for every other input.
    errors.extend(
        gating
            .iter()
            .filter(|m| m.ok && !m.shadow_ok)
            .map(|m| format!("{}: {}", m.member, m.shadow_detail)),
    );
    // #5518: an integrity failure is never a graceful degrade. A non-gating
    // member whose artifact failed verification is reported as an error, in the
    // same words `install_all` uses, because "skipped (no prebuilt for this
    // platform)" is the one sentence a tamper signal must never be rendered as.
    // `build` already flips `all_ok` for it, so leaving it under `skipped` would
    // put the two channels back into the disagreement #5806 closed.
    errors.extend(
        split
            .non_gating
            .iter()
            .filter(|m| !m.integrity_ok || !m.release_ok)
            .map(|m| format!("{}: {}", m.member, m.detail)),
    );
    // #13675: `build` fails the run for a non-gating, non-soft member's
    // failed service step, so the footer names it.
    errors.extend(
        split
            .non_gating
            .iter()
            .filter(|m| !m.soft && !m.service_ok)
            .map(|m| format!("{}: {}", m.member, m.service_detail)),
    );

    // #9396: the content step gates the exit code, so the footer names it.
    errors.extend(
        report
            .content
            .iter()
            .filter(|c| !c.ok)
            .map(|c| format!("content: {}", c.detail)),
    );
    // #12443: a failed Architect setup gates the exit code; name its retry.
    errors.extend(
        report
            .architect_setup
            .iter()
            .filter(|s| !s.ok)
            .flat_map(|s| s.lines.iter())
            .filter(|l| {
                use crate::commands::fleet_init_step::SetupStatus;
                matches!(l.status, SetupStatus::Failed | SetupStatus::NotRun)
            })
            .map(|l| l.line.clone()),
    );
    // #12488: so does the agent and skill deploy.
    errors.extend(
        report
            .agents_skills
            .iter()
            .filter(|d| !d.ok)
            .map(|d| format!("agents and skills: {}", d.detail)),
    );
    // #12488: and tm's own deployment check, which names its repair.
    errors.extend(
        report
            .tm_deployment
            .iter()
            .map(|f| format!("tm deployment check: {}", f.detail)),
    );
    // #11587: a failed signing gates the exit code too, so the footer names it.
    errors.extend(
        report
            .signing
            .iter()
            .filter(|s| {
                s.status == crate::commands::macos_signing::install_step::SignStatus::Failed
            })
            .map(|s| format!("signing: {}: {}", s.binary, s.detail)),
    );

    SummaryLines {
        headline: format!("installed {gating_ok}/{} {noun} component(s)", gating.len()),
        errors,
        skipped: split
            .non_gating
            .iter()
            // #13675: a failed service step is an error above, never a skip.
            .filter(|m| !m.ok && m.integrity_ok && m.release_ok && (m.soft || m.service_ok))
            .map(|m| {
                // #10042: a soft member was never asked for.
                if m.soft {
                    format!(
                        "{}: skipped (optional, used by a selected member)",
                        m.member
                    )
                } else {
                    // #12278: name the real cause, not a fixed platform reason.
                    let cause = m.detail.lines().next().unwrap_or_default();
                    format!("{}: skipped (optional: {cause})", m.member)
                }
            })
            // #12443: a non-gating Architect setup gap (a WARN, or the
            // `--no-service` skip) names its part and its own retry here.
            .chain(
                report
                    .architect_setup
                    .iter()
                    .flat_map(|s| s.lines.iter())
                    .filter(|l| {
                        use crate::commands::fleet_init_step::SetupStatus;
                        matches!(l.status, SetupStatus::Warn | SetupStatus::Skipped)
                    })
                    .map(|l| l.line.clone()),
            )
            .collect(),
    }
}

/// Build the install report from `outcomes`, then run the content step for
/// what `placed` holds (#9396), then the agent and skill deploy (#12488).
///
/// Why: one place orders the two — the step runs after every member's own
/// steps finished, and its failure only adds to the report.
/// What: [`InstallReport::build`] then [`InstallReport::with_content`] over
/// [`crate::commands::content_step::run_content_steps`], then the deploy and
/// tm's own deployment check (#12488), with its repair run in `check_dir`
/// (#12893).
/// Test: `install_runs_content_update_after_tm_lands`,
/// `a_failed_content_update_keeps_the_install_and_exits_non_zero`,
/// `install_fails_when_content_is_older_than_a_placed_binary`,
/// `install_deploys_agents_and_skills_after_tm_lands_12488`,
/// `a_deployment_gap_runs_the_repair_once_and_names_what_it_wrote_12893`,
/// `a_repair_written_outside_the_checked_locations_is_a_clean_install_12893`.
pub(super) fn report_with_content(
    outcomes: Vec<InstallOutcome>,
    placed: &[(String, std::path::PathBuf)],
    runner: &dyn CommandRunner,
    json: bool,
    check_dir: Option<&std::path::Path>,
) -> InstallReport {
    // #10588: the update, then a check that the content serves each placed binary.
    let content = crate::commands::content_step::run_content_steps(placed, runner, json);
    // #12488: then tm's own agent and skill deploy, which reads that content.
    let deploy = crate::commands::agent_skill_step::run_after_content(
        placed,
        content.as_ref(),
        runner,
        json,
    );
    // #12488: then tm's own deployment check, the engine `tm doctor` runs.
    let checked = crate::commands::agent_skill_step::check_tm_deployment(
        placed,
        deploy.as_ref(),
        runner,
        json,
        check_dir,
    );
    let mut report = InstallReport::build(outcomes)
        .with_content(content)
        .with_agents_skills(deploy)
        .with_tm_deployment(checked.finding);
    // #12893: what the repair wrote, read back from disk; or, for a passing
    // repair whose write was not read back, the statement that names no file.
    report.tm_repair = checked.wrote;
    report.tm_repair_not_read_back = checked.not_read_back;
    report
}

/// Shorten an install error to a single-line reason for the live checklist row.
///
/// Why: `install_one`'s `anyhow::Error` chains can be long / multi-line (a
/// health-gate mismatch message embeds a raw `--version` output); a checklist
/// row must stay one line so the block keeps reading cleanly.
/// What: Takes the first line of `e`'s `Display` output, truncated to 80
/// chars (with a `…` marker) if still too long.
/// Test: `tests::short_reason_truncates_long_and_multiline_errors`.
pub(super) fn short_reason(e: &anyhow::Error) -> String {
    const MAX: usize = 80;
    let first_line = e.to_string();
    let first_line = first_line.lines().next().unwrap_or_default();
    if first_line.chars().count() > MAX {
        let truncated: String = first_line.chars().take(MAX).collect();
        format!("{truncated}…")
    } else {
        first_line.to_owned()
    }
}

/// Print the human-readable install summary footer.
///
/// Why: After the component table, a one-line verdict tells the operator whether
/// everything landed. Graceful-degrade (demo-critical fix): the headline count
/// covers the gating set only, so an optional component with no prebuilt for
/// this platform never reads as a scary partial failure (e.g. the old
/// `installed 4/7`); optional gaps are listed separately as skipped.
/// What: renders [`summary_lines`] — the headline at info level, gating
/// failures at ERROR level, non-gating gaps at info level.
/// Test: Side-effect-only; the content is tested via [`summary_lines`].
pub(super) fn print_human_summary(report: &InstallReport) {
    let narr = narrator(false);
    let lines = summary_lines(report);
    let _ = narr.info(&lines.headline);
    for line in &lines.errors {
        let _ = narr.error(line);
    }
    for line in &lines.skipped {
        let _ = narr.info(line);
    }
}

/// The operator-facing text for a request naming something the stable set does
/// not contain.
///
/// Why (#4714): the message used to be just the offending names, so a mistyped
/// `cores` gave the operator nothing to correct it with — the bundle keywords
/// were undiscoverable from the failure. Naming them here, off
/// [`crate::commands::bundles::BUNDLE_KEYWORDS`], means the hint cannot go
/// stale as keywords are added.
///
/// What: `"unknown member(s): <names> (bundle keywords: agents, core)"`. The
/// exit code and the JSON envelope's shape are unchanged — only the `error`
/// string grows.
///
/// Test: `tests::unknown_members_message_names_bundle_keywords`.
// #10130: moved from `install.rs` to keep that file under the 500-SLOC cap.
pub(super) fn unknown_members_message(unknown: &[String]) -> String {
    format!(
        "unknown member(s): {} ({})",
        unknown.join(", "),
        keywords_hint()
    )
}

/// The reason `tctl install` refuses a resolved request with exit 3, if any.
///
/// Why (#10130): an unknown name and a name that resolves to an internal,
/// unpublished member are both requests `tctl` cannot carry out. Refusing the
/// internal case keeps a typed name from becoming a silent no-op under exit 0.
/// What: the [`unknown_members_message`] text when any name is unknown (it
/// wins), else one plain sentence per `unavailable` name, else `None`.
/// Test: `tests::explicit_install_of_internal_member_exits_3_with_reason`,
/// `tests::unknown_members_message_names_bundle_keywords`.
pub(super) fn selection_error(resolved: &TransitiveSelection) -> Option<String> {
    if !resolved.unknown.is_empty() {
        return Some(unknown_members_message(&resolved.unknown));
    }
    if resolved.unavailable.is_empty() {
        return None;
    }
    let reasons: Vec<String> = resolved
        .unavailable
        .iter()
        .map(|n| {
            format!(
                "{n} is internal and not published to crates.io; tctl cannot install it. \
                 Build it from a checkout."
            )
        })
        .collect();
    Some(reasons.join(" "))
}

/// The info lines `tctl install` prints about how the selection grew or shrank.
///
/// Why: #2036 tells the operator which members a dependency pulled in; #10130
/// adds one line per internal member the selection dropped, so a producer's
/// skipped bus is named once instead of fetched and reported "skipped".
/// What: [`describe_added`] over `added`, then
/// `"<name>: internal (not published), not installed"` per `internal_skipped`.
/// Test: `tests::install_of_a_producer_attempts_no_fetch_for_internal_bus`.
pub(super) fn selection_notes(resolved: &TransitiveSelection) -> Vec<String> {
    let mut lines = describe_added(&resolved.added);
    lines.extend(
        resolved
            .internal_skipped
            .iter()
            .map(|n| format!("{n}: internal (not published), not installed")),
    );
    lines
}
