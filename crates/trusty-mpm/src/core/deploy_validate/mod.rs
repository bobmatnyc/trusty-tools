//! Validate a managed workspace's deployed `.claude/{agents,skills}` payload
//! and `settings.json` against the expected per-project roster (issue #2158,
//! refined by #2171).
//!
//! Why: a managed worktree can launch with an INCOMPLETE `.claude/` payload —
//! missing agents, no deployed skills, a stripped `settings.json` with no
//! `outputStyle`/hooks, no per-workspace ownership manifest — silently,
//! because nothing ever diffed the deployed payload against what a complete
//! deploy must contain. This module is that diff: given a resolved
//! [`FrameworkPaths`], it enumerates every gap so callers (`tm doctor`, `tm
//! validate`, and the daemon spawn/resume path) can auto-repair or fail
//! loudly instead of handing the operator a half-provisioned session.
//! What: [`validate_workspace`] compares the deployed `.claude/agents/` and
//! `.claude/skills/` directories (plus their ownership manifests) against the
//! EXPECTED set [`expected_set::expected_agent_stems`] /
//! [`expected_set::expected_skill_stems`] resolve for this workspace — the
//! SAME per-project [`crate::core::manifest::HarnessPlan`]
//! `prepare_session_inner` computes before calling
//! [`crate::core::agent_deployer::deploy_agents_filtered`] /
//! [`crate::core::skill_deployer::deploy_skills_filtered`], not the
//! unconditional full bundled roster (issue #2171 — a workspace legitimately
//! provisioned from a FILTERED roster, e.g. every specialist `*-engineer`
//! present but the generic `engineer` catch-all deliberately excluded, was
//! previously reported incomplete for every excluded entry). When the plan
//! cannot be usefully reconstructed (its resolved source directory is empty
//! or missing), `expected_set` falls back to the workspace's OWN deployed
//! ownership manifest (validating internal consistency: every entry the
//! manifest claims to manage must exist on disk), and only when neither
//! yields anything falls back further to the unconditional full canonical
//! bundled roster (the pre-#2171 behavior) — see `expected_set`'s module doc
//! for the full fallback contract. [`validate_workspace`] also checks
//! `.claude/settings.json` (at [`FrameworkPaths::claude_home_dir`]) for a
//! resolvable `outputStyle`. #12077 part 4c: it no longer asks for a `hooks`
//! key or any tm hook group — tm's hooks ride each launch's `--settings` body,
//! and a repair that wrote them back into the project file would undo that on
//! every boot reconcile (`session_manager/reconcile.rs`).
//! [`validate_and_repair`] re-runs
//! [`crate::core::session_launch::prepare_session_with_repo_url`] — the exact
//! deploy pipeline `spawn_managed`/`resume_managed` already use — when the
//! initial validation finds gaps, then re-validates so callers can tell
//! whether the repair actually closed them.
//! Test: `validate_missing_agent_manifest_is_a_gap`,
//! `validate_missing_agent_is_a_gap`, `validate_missing_skill_manifest_is_a_gap`,
//! `validate_missing_skill_is_a_gap`, `an_absent_settings_file_is_not_a_gap_12077`,
//! `validate_missing_output_style_key_is_a_gap`,
//! `validate_unknown_output_style_id_is_a_gap`,
//! `validate_output_style_file_missing_is_a_gap`,
//! `a_hookless_settings_file_is_not_a_gap_12077`,
//! `validate_complete_workspace_has_no_gaps`,
//! `validate_filtered_but_manifest_matching_workspace_has_no_gaps`,
//! `validate_entry_missing_on_disk_but_in_manifest_is_still_a_gap`,
//! `validate_stale_broken_frontmatter_is_a_gap` (issue #3556),
//! `validate_well_formed_agent_is_not_flagged` (issue #3556),
//! `repair_closes_gaps_on_incomplete_workspace`,
//! `repair_is_a_noop_on_already_complete_workspace`,
//! `repair_closes_a_managed_tier_bundled_skill_gap` (issue #6586),
//! `a_stray_project_tier_bundled_skill_does_not_satisfy_completeness` (issue
//! #6586), `a_malformed_settings_file_is_a_fail_not_a_silent_pass`,
//! `a_repair_never_writes_hooks_into_the_project_file_12077`; the expected-set
//! resolution itself is covered by `expected_set`'s own test module.

use std::path::Path;

use trusty_agents_common::agents::frontmatter::validate_frontmatter;

use crate::core::agent_manifest::{self, AgentManifest, ManifestLoad};
use crate::core::bundle::OUTPUT_STYLES;
use crate::core::paths::FrameworkPaths;
use crate::core::skill_manifest;

mod expected_set;
use expected_set::{expected_agent_stems, expected_skill_stems};

/// One concrete gap between a deployed workspace and the canonical roster.
///
/// Why: `tm doctor`/`tm validate` and the spawn/resume auto-repair gate all
/// need to distinguish WHICH thing is missing, not just "incomplete" — the
/// doctor/CLI surfaces render `describe()`; the auto-repair gate only cares
/// whether [`ValidationReport::is_complete`] is `false`.
/// What: one variant per gap class this module can detect.
/// Test: one dedicated test per variant, listed on the module doc.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeploymentGap {
    /// `.claude/agents/.trusty-mpm-manifest.json` does not exist.
    AgentManifestMissing,
    /// The agent manifest exists but failed to parse.
    AgentManifestCorrupt(String),
    /// A canonical bundled agent (`<name>.md`) is not deployed on disk.
    AgentMissing(String),
    /// A deployed agent (`<name>.md`) is present but its frontmatter fails a
    /// strict YAML parse (issue #3556) — e.g. a stale copy predating the
    /// quote-on-emit fix in `trusty-agents-common::agents::builder`, still
    /// carrying an unquoted scalar that contains a colon. Deployed but
    /// unparseable is worse than missing: the agent silently fails to load at
    /// `tagent`/Claude Code runtime instead of surfacing here at deploy time.
    AgentFrontmatterInvalid(String, String),
    /// `.claude/skills/.trusty-mpm-skills-manifest.json` does not exist.
    SkillManifestMissing,
    /// The skill manifest exists but could not be read — malformed, or an I/O
    /// failure (#5626). Distinct from missing: the ledger is there and its
    /// contents are undetermined, so nothing in the tier is attributable.
    SkillManifestCorrupt(String),
    /// A canonical bundled skill (`<name>/SKILL.md`) is not deployed on disk.
    SkillMissing(String),
    /// `.claude/settings.json` itself does not exist. #12077: no longer
    /// reported; an absent file reads as `{}`, since a launch writes nothing
    /// there. Kept so a caller matching on it still builds.
    SettingsMissing,
    /// `.claude/settings.json` exists but is not valid JSON.
    SettingsMalformed(String),
    /// Neither the launch-settings record nor a settings file sets
    /// `outputStyle`.
    OutputStyleKeyMissing,
    /// #12077: the launch-settings record that carries `outputStyle` exists
    /// but cannot be read or parsed — carries the error, which names the file.
    LaunchSettingsRecordUnreadable(String),
    /// `outputStyle` names an id unknown to the bundled style catalog.
    OutputStyleUnknownId(String),
    /// The resolved style id's file is missing or empty under
    /// `.claude/output-styles/`.
    OutputStyleFileMissing(String),
    // #12077 part 4c: `HooksMissing` and the three #7849 project hook-group
    // gaps are retired; a project file owes tm no hook.
}

impl DeploymentGap {
    /// One-line, operator-facing description of the gap.
    ///
    /// Why: `tm doctor` and `tm validate` render gaps as plain text; keeping
    /// the phrasing here means both surfaces stay identical.
    /// What: a short, human-readable sentence naming what is wrong.
    /// Test: `describe_is_non_empty_for_every_variant`.
    pub fn describe(&self) -> String {
        match self {
            Self::AgentManifestMissing => format!(
                "agent ownership manifest ({}) is missing",
                agent_manifest::MANIFEST_FILE
            ),
            Self::AgentManifestCorrupt(detail) => format!("agent manifest is corrupt: {detail}"),
            Self::AgentMissing(name) => format!("agent `{name}` is not deployed"),
            Self::AgentFrontmatterInvalid(name, detail) => format!(
                "agent `{name}` is deployed but its frontmatter is not valid YAML: {detail} \
                 — run `tm install --reset-agents` (or delete the file and redeploy) to refresh it"
            ),
            Self::SkillManifestMissing => format!(
                "skill ownership manifest ({}) is missing",
                skill_manifest::SKILL_MANIFEST_FILE
            ),
            Self::SkillManifestCorrupt(detail) => format!("skill manifest is corrupt: {detail}"),
            Self::SkillMissing(name) => format!("skill `{name}` is not deployed"),
            Self::SettingsMissing => ".claude/settings.json is missing".to_string(),
            Self::SettingsMalformed(detail) => {
                format!(".claude/settings.json is not valid JSON: {detail}")
            }
            Self::OutputStyleKeyMissing => {
                "no outputStyle on the launch-settings record or in settings.json".to_string()
            }
            Self::LaunchSettingsRecordUnreadable(detail) => format!(
                "the launch-settings record that carries outputStyle is unreadable: {detail} \
                 — fix or delete that file, then re-run `tm validate --repair`"
            ),
            Self::OutputStyleUnknownId(id) => {
                format!("outputStyle {id:?} is not a known trusty-mpm style")
            }
            Self::OutputStyleFileMissing(id) => {
                format!("outputStyle {id:?} has no deployed style file")
            }
        }
    }
}

/// The outcome of [`validate_workspace`].
///
/// Why: callers need both the raw gap list (for detailed reporting) and a
/// single completeness verdict (for the spawn/resume gate).
/// What: an ordered [`Vec<DeploymentGap>`]; empty means complete.
/// #12488: `notes` carries states that are not gaps, such as
/// [`OUTPUT_STYLE_AT_FIRST_LAUNCH`]; a note never makes a report incomplete.
/// Test: `validate_complete_workspace_has_no_gaps`,
/// `a_fresh_home_with_no_launch_record_is_not_a_gap_12488`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ValidationReport {
    /// Every gap found, in the order the probes ran.
    pub gaps: Vec<DeploymentGap>,
    /// Informational lines that are not gaps (#12488).
    pub notes: Vec<String>,
}

/// The note for a project no session has launched in yet (#12488): it has no
/// launch-settings record, and the first launch writes `outputStyle` on it.
pub const OUTPUT_STYLE_AT_FIRST_LAUNCH: &str =
    "output style is set at first launch (no launch-settings record yet)";

/// Whether a project awaits its first launch (#12488): no `outputStyle` set in
/// any scope and no launch-settings record.
///
/// Why: `tm validate`, the doctor `deployment` row and the doctor
/// `output_style` row must agree on the one state that is a note, not a gap
/// or a warning; one predicate keeps them from drifting.
/// What: `true` only when `style` is `None` and `record_exists` is `false`.
/// The caller reads the record first: an unreadable record is the caller's
/// error, never `false` here.
/// Test: `a_fresh_home_with_no_launch_record_is_not_a_gap_12488`,
/// `a_launch_record_without_an_output_style_is_still_a_gap_12488`,
/// `output_style_is_informational_before_the_first_launch_12488`,
/// `output_style_warns_when_a_launch_record_carries_no_style_12488`.
pub(crate) fn awaits_first_launch(style: Option<&str>, record_exists: bool) -> bool {
    style.is_none() && !record_exists
}

impl ValidationReport {
    /// Whether the deployment is complete (no gaps found).
    ///
    /// Why: the spawn/resume gate and `tm validate`'s exit code both reduce
    /// to this single boolean.
    /// What: `true` iff `gaps` is empty.
    /// Test: `validate_complete_workspace_has_no_gaps`.
    pub fn is_complete(&self) -> bool {
        self.gaps.is_empty()
    }

    /// Which repair `tm validate --repair` would run against this report.
    ///
    /// Why (#10425): `--repair --dry-run` must name the repair the real run
    /// takes, so the preview and [`repair_with`] read the same decision.
    /// What: [`RepairPlan::Nothing`] when complete, else
    /// [`RepairPlan::RerunPipeline`] (#12077 part 4c: the hook-group resync is
    /// retired).
    /// Test: `repair_plan_matches_the_branch_repair_takes`.
    pub fn repair_plan(&self) -> RepairPlan {
        if self.is_complete() {
            RepairPlan::Nothing
        } else {
            RepairPlan::RerunPipeline
        }
    }
}

/// The repair `tm validate --repair` selects for a report (#10425).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepairPlan {
    /// The workspace is complete; nothing runs.
    Nothing,
    /// Re-run the session preparation pipeline over the whole `.claude/` tier.
    RerunPipeline,
}

impl RepairPlan {
    /// One operator-facing line naming what the repair would write.
    ///
    /// Why: a dry run must not claim a file-level effect it has not computed;
    /// the pipeline decides each write when it runs, so the line says that.
    /// Test: `repair_plan_matches_the_branch_repair_takes`.
    pub fn describe(self) -> &'static str {
        match self {
            Self::Nothing => "nothing — the deployment is complete",
            Self::RerunPipeline => {
                "re-run the session preparation pipeline, which may rewrite .claude/agents, \
                 .claude/skills and the output styles; the exact files are decided when it runs, \
                 so this preview lists the gaps it must close, not each write"
            }
        }
    }
}

/// Validate `fw`'s deployed `.claude/{agents,skills}` payload and
/// `settings.json` against the canonical bundled roster.
///
/// Why: the single entry point behind `tm doctor`'s manifest-completeness
/// check, `tm validate`, and the daemon's pre-handoff spawn/resume gate — one
/// implementation means the three surfaces can never disagree about what
/// "complete" means.
/// What: runs the agent, skill, and settings probes in order and folds their
/// findings into a [`ValidationReport`]. Pure filesystem reads — no writes.
/// Test: every `validate_*` test in this module's `tests` submodule.
pub fn validate_workspace(fw: &FrameworkPaths) -> ValidationReport {
    validate_workspace_at(fw, &fw.claude_home_dir().join(".claude"))
}

/// [`validate_workspace`] with `settings.json` and `output-styles/` read from
/// `settings_dir` instead of `<claude_home_dir>/.claude` (#9156).
///
/// Why: `tm doctor`'s `deployment` row checks the user tier the session reads,
/// which is `CLAUDE_CONFIG_DIR` when that is set. `tm validate` and the
/// spawn/resume gate keep [`validate_workspace`]; only the doctor row calls
/// this.
/// What: the same probes, the settings read from `settings_dir`.
/// Test: `deployment_check_reads_settings_from_claude_config_dir`.
pub(crate) fn validate_workspace_in(fw: &FrameworkPaths, settings_dir: &Path) -> ValidationReport {
    validate_workspace_at(fw, settings_dir)
}

/// The probe sequence, with the settings dir named by the caller.
fn validate_workspace_at(fw: &FrameworkPaths, settings_dir: &Path) -> ValidationReport {
    let mut gaps = Vec::new();
    let mut notes = Vec::new();
    validate_agents(fw, &mut gaps);
    validate_skills(fw, &mut gaps);
    validate_settings(fw, settings_dir, &mut gaps, &mut notes);
    ValidationReport { gaps, notes }
}

/// Probe the deployed agent roster against the EXPECTED per-project set
/// (issue #2171 — see [`expected_set::expected_agent_stems`]).
fn validate_agents(fw: &FrameworkPaths, gaps: &mut Vec<DeploymentGap>) {
    // #4409: the deployed agent roster lives in the tm-managed config dir, not
    // in the workspace's `.claude/agents/`. Probing the workspace tier here
    // after the flip would report every expected agent missing and drive the
    // spawn/resume gate into a permanent repair loop.
    let target = fw.agent_deploy_dir();
    let manifest = match AgentManifest::load_checked(&target) {
        ManifestLoad::Corrupt(detail) => {
            gaps.push(DeploymentGap::AgentManifestCorrupt(detail));
            None
        }
        ManifestLoad::Ok(m) => {
            if !target.join(agent_manifest::MANIFEST_FILE).is_file() {
                gaps.push(DeploymentGap::AgentManifestMissing);
            }
            Some(m)
        }
    };
    for name in expected_agent_stems(fw, manifest.as_ref()) {
        let path = target.join(format!("{name}.md"));
        if !path.is_file() {
            gaps.push(DeploymentGap::AgentMissing(name));
            continue;
        }
        // Issue #3556: presence on disk is not enough — a deployed copy can
        // predate the quote-on-emit composer fix and still carry frontmatter
        // a strict YAML parser rejects. Catch that here, at deploy-validation
        // time, rather than letting it fail silently at `tagent` runtime.
        if let Ok(content) = std::fs::read_to_string(&path)
            && let Err(detail) = validate_frontmatter(&content)
        {
            gaps.push(DeploymentGap::AgentFrontmatterInvalid(name, detail));
        }
    }
}

/// Probe the deployed skill roster against the EXPECTED per-project set
/// (issue #2171 — see [`expected_set::expected_skill_stems`]).
fn validate_skills(fw: &FrameworkPaths, gaps: &mut Vec<DeploymentGap>) {
    // #6586: the expected set is the BUNDLED roster, and bundled skills are
    // user-tier only now — so probing the project tier for them would report
    // every one of them missing on a workspace that is in fact complete.
    // `FrameworkPaths::skill_deploy_dir` is the ONE derivation of that tier;
    // `session_launch::skills` deploys through it too, so this probe and the
    // repair that closes its gaps read the same directory by construction.
    // A stray bundled copy left in a project's own `.claude/skills` by an older
    // binary is deliberately NOT consulted here — `tm doctor`'s
    // `skill_project_tier` reports it, and it must not satisfy completeness.
    let target = fw.skill_deploy_dir();
    let manifest_present = target.join(skill_manifest::SKILL_MANIFEST_FILE).is_file();
    if !manifest_present {
        gaps.push(DeploymentGap::SkillManifestMissing);
    }
    // #5626: a ledger that is present but unreadable is its own gap. Folding it
    // into `None` made `expected_skill_stems` fall back to the bundled roster
    // and report every skill as deployed-or-missing against a ledger nobody read.
    let manifest = match manifest_present.then(|| skill_manifest::SkillManifest::load(&target)) {
        None => None,
        Some(Ok(m)) => Some(m),
        Some(Err(e)) => {
            gaps.push(DeploymentGap::SkillManifestCorrupt(format!(
                "{}: {e}",
                target.join(skill_manifest::SKILL_MANIFEST_FILE).display()
            )));
            None
        }
    };
    for name in expected_skill_stems(fw, manifest.as_ref()) {
        if !target.join(&name).join("SKILL.md").is_file() {
            gaps.push(DeploymentGap::SkillMissing(name));
        }
    }
}

/// Probe `.claude/settings.json` for a resolvable `outputStyle`.
///
/// #12077: `outputStyle` is read from the launch-settings record first, then
/// from the file; see [`effective_output_style`]. An absent file reads as
/// `{}`: a launch writes no key into it, so a clean project has none.
/// #12488: no `outputStyle` anywhere AND no launch record is the state of a
/// project no session has launched in; it is a note, not a gap. A record that
/// exists without the key is still [`DeploymentGap::OutputStyleKeyMissing`].
/// Test: `an_absent_settings_file_is_not_a_gap_12077`,
/// `a_fresh_home_with_no_launch_record_is_not_a_gap_12488`,
/// `a_launch_record_without_an_output_style_is_still_a_gap_12488`.
fn validate_settings(
    fw: &FrameworkPaths,
    settings_dir: &Path,
    gaps: &mut Vec<DeploymentGap>,
    notes: &mut Vec<String>,
) {
    let settings_path = settings_dir.join("settings.json");
    let text = match std::fs::read_to_string(&settings_path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => "{}".to_owned(),
        Err(e) => {
            gaps.push(DeploymentGap::SettingsMalformed(e.to_string()));
            return;
        }
    };
    let value: serde_json::Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => {
            gaps.push(DeploymentGap::SettingsMalformed(e.to_string()));
            return;
        }
    };

    match effective_output_style(fw, &value) {
        Err(detail) => gaps.push(DeploymentGap::LaunchSettingsRecordUnreadable(detail)),
        // #12488: only the exact "never launched" state is downgraded.
        Ok((_, true)) => notes.push(OUTPUT_STYLE_AT_FIRST_LAUNCH.to_owned()),
        Ok((None, false)) => gaps.push(DeploymentGap::OutputStyleKeyMissing),
        Ok((Some(id), false)) => match OUTPUT_STYLES.iter().find(|s| s.id == id) {
            None => gaps.push(DeploymentGap::OutputStyleUnknownId(id)),
            Some(style) => {
                let style_path = settings_dir.join("output-styles").join(style.file_name);
                let deployed = std::fs::metadata(&style_path)
                    .map(|m| m.len() > 0)
                    .unwrap_or(false);
                if !deployed {
                    gaps.push(DeploymentGap::OutputStyleFileMissing(id));
                }
            }
        },
    }

    // #12077 part 4c: no `hooks` probe. A project file owes tm no hook, and a
    // gap here was the `HooksMissing` repair that wrote them back on boot.
}

/// The `outputStyle` a launch in `fw`'s project runs with (#12077).
///
/// Why: a 4a launch delivers `outputStyle` on the launch-settings record and
/// writes it into no settings file, so a probe of the file alone reported a
/// gap no repair could close, and every managed spawn logged "deployment
/// incomplete".
/// What: the record's value (the `--settings` flag tier outranks every file),
/// else `settings` (the parsed `settings.json`), else the project's
/// `settings.local.json`, which the launch leaves to win
/// (`launch_keys_for`). The style is `None` when none sets it. #12488: the
/// second value is [`awaits_first_launch`] over that style and the record.
///
/// # Errors
///
/// The record's read or parse error, as text naming the file. It is a gap,
/// never a pass and never a fall-through to the file's value.
///
/// Test: `a_record_output_style_closes_the_key_gap_12077`,
/// `a_record_output_style_still_needs_its_style_file_12077`,
/// `an_unreadable_launch_record_is_a_gap_never_a_pass_12077`,
/// `a_fresh_home_with_no_launch_record_is_not_a_gap_12488`.
fn effective_output_style(
    fw: &FrameworkPaths,
    settings: &serde_json::Value,
) -> Result<(Option<String>, bool), String> {
    let style = |value: &serde_json::Value| {
        value
            .get(crate::core::session_launch::launch_keys::OUTPUT_STYLE_KEY)
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    };
    let project = fw.claude_home_dir();
    let record = crate::core::session_launch::read_launch_keys(&project)
        .map_err(|e| e.to_string())?
        .map(serde_json::Value::Object);
    let local = || {
        std::fs::read_to_string(project.join(".claude").join("settings.local.json"))
            .ok()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
    };
    let id = record
        .as_ref()
        .and_then(style)
        .or_else(|| style(settings))
        .or_else(|| local().as_ref().and_then(style));
    let first_launch = awaits_first_launch(id.as_deref(), record.is_some());
    Ok((id, first_launch))
}

/// The outcome of [`validate_and_repair`].
///
/// Why: callers (the spawn/resume gate, `tm validate --repair`) need to know
/// not just the final state but whether a repair was attempted and whether it
/// actually closed the gaps found before it ran.
/// What: the pre-repair and post-repair [`ValidationReport`]s, whether the
/// repair succeeded, and the repair error (if any). `attempted` says whether
/// the pipeline ran: on gaps, or (#12488) on a note at the launch gate.
/// Test: `repair_closes_gaps_on_incomplete_workspace`,
/// `repair_is_a_noop_on_already_complete_workspace`,
/// `repair_is_not_reported_when_the_pipeline_fails_fatally`.
#[derive(Debug)]
pub struct RepairOutcome {
    /// Validation result before any repair attempt.
    pub before: ValidationReport,
    /// Validation result after the repair attempt (equals `before` when no
    /// repair ran).
    pub after: ValidationReport,
    /// Whether the pipeline ran: `before` had gaps, or (#12488) the launch gate
    /// saw a note — a complete `before` then still ran a repair.
    pub attempted: bool,
    /// Whether the repair SUCCEEDED — it ran, the pipeline returned no error,
    /// and it left the workspace complete.
    ///
    /// #4781: this used to mean "an attempt ran", set unconditionally on the
    /// repair path, so a fatally-refused repair still reported `true`.
    pub repaired: bool,
    /// The repair pipeline's error, if [`crate::core::session_launch::prepare_session_with_repo_url`]
    /// returned `Err`. A repair that ran but left gaps (a partial repair) is
    /// NOT an error here — check `after.is_complete()` for that.
    pub repair_error: Option<String>,
}

impl RepairOutcome {
    /// Whether the workspace is complete after this repair attempt.
    ///
    /// Why: the spawn/resume gate's final pass/fail decision reduces to this
    /// one call.
    /// What: delegates to `after.is_complete()`.
    /// Test: covered by every `repair_*` test.
    pub fn is_complete(&self) -> bool {
        self.after.is_complete()
    }
}

/// Validate `workspace`, and if incomplete, re-run the deploy pipeline and
/// re-validate.
///
/// Why (#2158): a managed session must never be handed to the operator with a
/// silently-incomplete `.claude/` payload. Auto-repair is preferred over
/// failing outright — most gaps (a missing agent, a stale output-style file)
/// are exactly what re-running the deploy step fixes, and the deploy
/// machinery ([`crate::core::agent_deployer::deploy_agents_filtered`] /
/// [`crate::core::skill_deployer::deploy_skills_filtered`]) is already safe
/// to re-run (checksum-based skip of user-modified files, additive `.mcp.json`
/// merges). This reuses the EXACT pipeline `spawn_managed`/
/// `spawn_managed_inproject`/`resume_managed` already call for a fresh
/// session — no parallel repair implementation to drift from it.
/// What: calls [`validate_workspace`]; if complete, returns immediately with
/// `repaired: false`. Otherwise calls
/// [`crate::core::session_launch::prepare_session_with_repo_url`]`(fw,
/// workspace, repo_url)` (the #2149 roster/output-style/hooks pipeline),
/// re-validates, and returns both reports plus any repair error. `repaired` is
/// derived from the re-validation, so it is `true` only when the repair left no
/// error and no gaps (#4781).
/// Test: `repair_closes_gaps_on_incomplete_workspace`,
/// `repair_is_a_noop_on_already_complete_workspace`,
/// `repair_is_not_reported_when_the_pipeline_fails_fatally`.
pub fn validate_and_repair(
    fw: &FrameworkPaths,
    workspace: &Path,
    repo_url: Option<&str>,
) -> RepairOutcome {
    validate_and_repair_with_exe(fw, workspace, repo_url, None)
}

/// [`validate_and_repair`] with the user home and config dir named (#8545).
///
/// Why: the repair's session preparation writes the user-tier trust seed under
/// a home (#12077: and no `statusLine`); a daemon pinned to a test home must not reach `$HOME`.
/// #9999: the daemon's `RepairHost` also names the config dir, so the tier
/// follows `CLAUDE_CONFIG_DIR` as `tm validate --repair` does (#9846).
/// #12488: this is the launch gate (spawn, resume, boot reconcile). It also
/// repairs a report whose only finding is a note: resume never prepares the
/// session, so a lost launch record would otherwise stay lost and the session
/// would launch without `outputStyle`. `tm validate --repair` does not.
/// What: the same repair, with `home` and `claude_config_dir` handed to
/// [`crate::core::session_launch::prepare_session_for_repair_in`].
/// Test: `the_claim_is_still_held_when_the_route_types_into_the_pane`,
/// `repair_writes_auto_memory_off`,
/// `the_daemon_repair_writes_the_user_tier_under_the_config_dir_9999`,
/// `the_gate_rewrites_a_missing_launch_record_before_resume_12488`.
pub fn validate_and_repair_under(
    fw: &FrameworkPaths,
    workspace: &Path,
    repo_url: Option<&str>,
    home: Option<&Path>,
    claude_config_dir: Option<&Path>,
) -> RepairOutcome {
    repair_with(fw, workspace, repo_url, None, home, claude_config_dir, true)
}

/// [`validate_and_repair`] with the hook binary pinned by the caller.
///
/// Why (#7244): the repair pipeline resolves the hook binary, which refuses a
/// build-artifact binary. A test process IS one, and a CI runner has no
/// installed `tm`. Pinning the path keeps the assertion about the pipeline.
/// What: [`repair_with`], forwarding `hook_exe` to
/// [`crate::core::session_launch::prepare_session_for_repair_in`], with the
/// process home and `CLAUDE_CONFIG_DIR` as the user tier (#9846).
/// Test: `repair_closes_gaps_on_incomplete_workspace`.
pub fn validate_and_repair_with_exe(
    fw: &FrameworkPaths,
    workspace: &Path,
    repo_url: Option<&str>,
    hook_exe: Option<&Path>,
) -> RepairOutcome {
    // #9846: the user tier `tm doctor` reads — `CLAUDE_CONFIG_DIR` when set.
    let home = dirs::home_dir();
    let ambient = crate::core::session_record::claude_config_dir_override();
    // #13351: `tm validate --repair` in a sandbox stays inside it.
    let scope = crate::core::launch_home::sandbox_scope();
    repair_scoped(
        fw,
        workspace,
        repo_url,
        hook_exe,
        home.as_deref(),
        ambient,
        &scope,
    )
}

/// [`validate_and_repair_with_exe`] with the home, `CLAUDE_CONFIG_DIR` and the
/// sandbox scope passed in (#13351).
///
/// Why: `tm validate --repair` passed the caller's raw `CLAUDE_CONFIG_DIR`, so
/// in a sandbox it read and rewrote the operator's live config dir.
/// What: the user tier from
/// [`crate::core::session_launch::config_dir_for_home_in`] under `scope`, then
/// [`repair_with`]. An unknown sandbox dir repairs nothing: the outcome holds
/// the validation report and the refusal as `repair_error`.
/// #13351 PR 2: in a sandbox, `fw` and the home prep writes under are rebased
/// onto `<sandbox>/home` ([`workspace_paths_in`]); the caller's `trusty_mpm_root`
/// is kept.
/// Test: `a_sandboxed_repair_leaves_the_live_config_dir_byte_identical_13351`,
/// `a_sandboxed_repair_deploys_nothing_under_the_real_home_13351`.
pub(crate) fn repair_scoped(
    fw: &FrameworkPaths,
    workspace: &Path,
    repo_url: Option<&str>,
    hook_exe: Option<&Path>,
    home: Option<&Path>,
    ambient: Option<std::path::PathBuf>,
    scope: &crate::core::launch_home::SandboxScope,
) -> RepairOutcome {
    let config_dir =
        crate::core::session_launch::config_dir_for_home_in(home, home, ambient, scope);
    // #13351: the home and layout prep deploys under; `Off` keeps the caller's.
    let rebased = match scope {
        crate::core::launch_home::SandboxScope::Off => {
            Ok((fw.clone(), home.map(Path::to_path_buf)))
        }
        _ => workspace_paths_in(workspace, scope).and_then(|mut paths| {
            paths.trusty_mpm_root = fw.trusty_mpm_root.clone();
            Ok((paths, scope.launch_home(None)?))
        }),
    };
    match config_dir.and_then(|dir| rebased.map(|(fw, home)| (dir, fw, home))) {
        Ok((config_dir, fw, home)) => repair_with(
            &fw,
            workspace,
            repo_url,
            hook_exe,
            home.as_deref(),
            config_dir.as_deref(),
            false,
        ),
        // #13351: fail closed; no prep runs, so nothing is written.
        Err(why) => {
            let before = validate_workspace(fw);
            RepairOutcome {
                after: before.clone(),
                before,
                attempted: false,
                repaired: false,
                repair_error: Some(why),
            }
        }
    }
}

/// The layout `tm validate` checks and repairs for `workspace` (#13351).
///
/// Why: #13351 — `tm validate --repair` built its layout from the real config
/// base, so in a sandbox it deployed agents and skills into the live
/// claude-config.
/// What: `Off` → [`FrameworkPaths::for_managed_workspace`], unchanged; `Root` →
/// the same layout under the config base of `<sandbox>/home`
/// ([`crate::core::launch_home::SandboxScope::launch_home`], which checks that
/// base stays inside the sandbox dir); `Unresolved`, a path that leads out, or
/// a malformed `install.toml` there, → `Err`.
/// Test: `a_sandboxed_repair_deploys_nothing_under_the_real_home_13351`,
/// `a_sandboxed_repair_refuses_a_config_dir_outside_the_sandbox_13351`.
pub fn workspace_paths_in(
    workspace: &Path,
    scope: &crate::core::launch_home::SandboxScope,
) -> Result<FrameworkPaths, String> {
    match scope.launch_home(None)? {
        Some(home) => {
            let base = crate::core::config_base::try_config_base_under(&home)
                .map_err(|err| format!("refusing to validate the sandbox: {err}"))?;
            Ok(FrameworkPaths::for_managed_workspace_under(base, workspace))
        }
        None => Ok(FrameworkPaths::for_managed_workspace(workspace)),
    }
}

/// The shared body of the `validate_and_repair*` entry points.
///
/// Why (#7763): the hook binary, the user home and (#9846) the user tier's
/// config dir are host inputs a caller may pin, and each public wrapper pins a
/// different subset. One body keeps them from drifting.
/// What: validate; return early when complete; otherwise re-run the
/// preparation pipeline through
/// [`crate::core::session_launch::prepare_session_for_repair_in`] and
/// re-validate. #12488: `repair_notes` also runs it for a complete report
/// that carries a note; the pipeline runs once, never in a loop.
/// Test: `repair_closes_gaps_on_incomplete_workspace`,
/// `repair_writes_auto_memory_off`,
/// `repair_is_not_reported_when_the_pipeline_fails_fatally`,
/// `repair_writes_the_user_tier_under_claude_config_dir`,
/// `the_gate_rewrites_a_missing_launch_record_before_resume_12488`.
fn repair_with(
    fw: &FrameworkPaths,
    workspace: &Path,
    repo_url: Option<&str>,
    hook_exe: Option<&Path>,
    home: Option<&Path>,
    claude_config_dir: Option<&Path>,
    repair_notes: bool,
) -> RepairOutcome {
    let before = validate_workspace(fw);
    // #10425: the same decision `tm validate --repair --dry-run` previews.
    // #12488: the launch gate also repairs a note (a lost launch record).
    let on_note = repair_notes && !before.notes.is_empty();
    if before.repair_plan() == RepairPlan::Nothing && !on_note {
        return RepairOutcome {
            after: before.clone(),
            before,
            attempted: false,
            repaired: false,
            repair_error: None,
        };
    }

    let repair_error = match crate::core::session_launch::prepare_session_for_repair_in(
        fw,
        workspace,
        repo_url,
        hook_exe,
        home,
        claude_config_dir,
    ) {
        Ok(report) if !report.roster_errors.is_empty() => Some(report.roster_errors.join("; ")),
        Ok(_) => None,
        Err(e) => Some(e.to_string()),
    };

    let after = validate_workspace(fw);
    // #4781: `repaired` is a statement about the OUTCOME, never about the
    // attempt — a fatally-refused repair left the workspace exactly as broken
    // as it found it.
    let repaired = repair_error.is_none() && after.is_complete();
    RepairOutcome {
        before,
        after,
        attempted: true,
        repaired,
        repair_error,
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
