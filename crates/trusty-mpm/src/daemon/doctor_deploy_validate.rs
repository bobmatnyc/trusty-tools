//! `tm doctor` full manifest-completeness check (issue #2158).
//!
//! Why: the pre-existing `agents`/`skills`/`output_style` probes each check
//! ONE facet in isolation (non-empty directory, resolvable style id) but
//! never diff the deployed payload against the canonical bundled roster as a
//! whole — a managed workspace could pass all three individually while still
//! missing several agents, carrying no ownership manifest, or missing the
//! `hooks` key, none of which the narrower probes catch. This check closes
//! that gap by delegating to [`crate::core::deploy_validate::validate_workspace`],
//! the same diff engine `tm validate` and the daemon's spawn/resume
//! auto-repair gate use, so all three surfaces report identical
//! completeness verdicts. Split into its own file (mirroring the existing
//! `doctor_output_style.rs` / `doctor_fs_checks.rs` split) to keep `doctor.rs`
//! under the 500-SLOC production cap.
//! What: [`check_deployment_completeness`] takes the already-resolved
//! [`FrameworkPaths`] `run_doctor` built for `project_dir` (home-relative when
//! no project is scoped) and folds every [`DeploymentGap`] into one
//! [`DoctorCheck`] — `Ok` when complete, `Fail` naming every gap otherwise.
//! Test: `deployment_check_ok_when_complete`, `deployment_check_fail_lists_gaps`.

use std::path::PathBuf;

use crate::core::deploy_validate::{validate_workspace, validate_workspace_in};
use crate::core::doctor::{CheckStatus, DoctorCheck};
use crate::core::paths::FrameworkPaths;
use crate::core::session_record::claude_config_dir_override;

/// Probe deployment completeness by diffing against the canonical bundled roster.
///
/// Why: see the module doc — this is the single check that catches a
/// partially-provisioned `.claude/` payload as a whole, not just one facet
/// of it.
/// What: `Ok` when [`validate_workspace`] finds no gaps; `Fail` naming every
/// gap (semicolon-joined, capped implicitly by the small roster size so the
/// message stays readable) plus the actionable hint to run `tm validate
/// --repair` otherwise.
/// #9156: a home-scoped run reads `settings.json` from `CLAUDE_CONFIG_DIR`
/// when that is set; see [`user_tier_settings_dir`].
/// #12488: a project with no launch record yet passes, its report's note
/// appended; a launched project missing its style still fails.
/// Test: `deployment_check_ok_when_complete`, `deployment_check_fail_lists_gaps`,
/// `deployment_check_passes_a_fresh_home_with_no_launch_record_12488`,
/// `deployment_check_fails_a_launch_record_without_output_style_12488`,
/// `deployment_check_reads_settings_from_claude_config_dir`,
/// `deployment_check_keeps_the_project_tier_under_claude_config_dir`.
pub(super) fn check_deployment_completeness(paths: &FrameworkPaths) -> DoctorCheck {
    let report = match user_tier_settings_dir(paths) {
        Some(dir) => validate_workspace_in(paths, &dir),
        None => validate_workspace(paths),
    };
    if report.is_complete() {
        // #12488: a note (no launch record yet) rides an `Ok` row, never a fail.
        let mut message =
            "deployed .claude/{agents,skills} and settings.json match the canonical roster"
                .to_owned();
        for note in &report.notes {
            message.push_str("; ");
            message.push_str(note);
        }
        return DoctorCheck::new("deployment", CheckStatus::Ok, message);
    }
    let detail: Vec<String> = report.gaps.iter().map(|g| g.describe()).collect();
    DoctorCheck::new(
        "deployment",
        CheckStatus::Fail,
        format!(
            "{} deployment gap(s) found: {} — run `tm validate --repair` to fix",
            detail.len(),
            detail.join("; ")
        ),
    )
}

/// The active Claude config dir, when `paths` is scoped to the user tier.
///
/// Why (#9156): a home-scoped run reads `<home>/.claude/settings.json`, but a
/// session launched with `CLAUDE_CONFIG_DIR` reads its user tier from that dir.
/// A project-scoped run reads the project's own `.claude/`, which
/// `CLAUDE_CONFIG_DIR` does not replace.
/// What: [`claude_config_dir_override`] when `paths.claude_home_dir()` is the
/// one an unscoped layout over the same root picks, else `None`.
/// Test: `deployment_check_reads_settings_from_claude_config_dir`,
/// `deployment_check_keeps_the_project_tier_under_claude_config_dir`.
fn user_tier_settings_dir(paths: &FrameworkPaths) -> Option<PathBuf> {
    // #11821 P3: with a relocated config dir, `root`'s parent is not `$HOME`.
    let home_scoped =
        FrameworkPaths::from_root(&paths.root).claude_home_dir() == paths.claude_home_dir();
    home_scoped.then(claude_config_dir_override).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secret_source::test_env::EnvVarGuard;
    use std::path::Path;

    /// Seed the agent and skill ownership manifests `paths` deploys into.
    fn seed_manifests(paths: &FrameworkPaths) {
        let agents_dir = paths.agent_deploy_dir();
        std::fs::create_dir_all(&agents_dir).unwrap();
        crate::core::agent_manifest::AgentManifest::default()
            .save(&agents_dir)
            .unwrap();
        // #6586: the skill ownership manifest the probe reads lives beside the
        // bundled roster, in the managed config-dir tier — not the project's.
        let skills_dir = paths.skill_deploy_dir();
        std::fs::create_dir_all(&skills_dir).unwrap();
        crate::core::skill_manifest::SkillManifest::default()
            .save(&skills_dir)
            .unwrap();
    }

    /// Seed a complete `settings.json` and its output style under `claude_dir`.
    fn seed_settings(claude_dir: &Path) {
        std::fs::create_dir_all(claude_dir).unwrap();
        let style_dir = claude_dir.join("output-styles");
        std::fs::create_dir_all(&style_dir).unwrap();
        let default_style = crate::core::bundle::OUTPUT_STYLES[0];
        std::fs::write(
            style_dir.join(default_style.file_name),
            default_style.content(crate::core::content_source::test_support::rc()),
        )
        .unwrap();
        std::fs::write(
            claude_dir.join("settings.json"),
            r#"{"outputStyle": "trusty-mpm", "hooks": {"SessionStart": []}}"#,
        )
        .unwrap();
    }

    // #9156: `#[serial]` with `CLAUDE_CONFIG_DIR` unset, so the ambient value a
    // tm session exports cannot point this test at the operator's config dir.
    #[serial_test::serial]
    #[test]
    fn deployment_check_ok_when_complete() {
        // An entirely empty temp dir has no canonical source agents/skills to
        // diff against (both `agent_source_dir()`/`skill_source_dir()` and the
        // deploy targets are empty), so there is nothing to report missing —
        // the settings.json probes are the only ones that can still fail, so
        // seed a minimal complete settings.json plus manifests.
        let _env = EnvVarGuard::unset("CLAUDE_CONFIG_DIR");
        let tmp = tempfile::tempdir().unwrap();
        let mut paths = FrameworkPaths::under(tmp.path());
        paths.trusty_mpm_root = None;
        seed_manifests(&paths);
        seed_settings(&paths.claude_home_dir().join(".claude"));

        let check = check_deployment_completeness(&paths);
        assert_eq!(check.status, CheckStatus::Ok, "message: {}", check.message);
    }

    /// REGRESSION (#9156): with `CLAUDE_CONFIG_DIR` set, a home-scoped run
    /// reads `settings.json` and the output style from that dir, not
    /// `<home>/.claude`.
    #[serial_test::serial]
    #[test]
    fn deployment_check_reads_settings_from_claude_config_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let config_dir = tmp.path().join("claude-config");
        let mut paths = FrameworkPaths::under(tmp.path().join("home"));
        paths.trusty_mpm_root = None;
        seed_manifests(&paths);
        // `<home>/.claude/settings.json` is absent; only the config dir has one.
        seed_settings(&config_dir);
        let _env = EnvVarGuard::set("CLAUDE_CONFIG_DIR", &config_dir);

        let check = check_deployment_completeness(&paths);
        assert_eq!(check.status, CheckStatus::Ok, "message: {}", check.message);
    }

    /// #9156: a project-scoped run keeps reading the project's own
    /// `.claude/settings.json`; `CLAUDE_CONFIG_DIR` replaces the user tier only.
    #[serial_test::serial]
    #[test]
    fn deployment_check_keeps_the_project_tier_under_claude_config_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let config_dir = tmp.path().join("claude-config");
        let project = tmp.path().join("project");
        let mut paths =
            FrameworkPaths::for_managed_workspace_under(tmp.path().join("home"), &project);
        paths.trusty_mpm_root = None;
        seed_manifests(&paths);
        seed_settings(&config_dir);
        // #12593: the record path hashes the canonical dir, and a missing dir
        // cannot canonicalise, so on macOS (`/var` -> `/private/var`) the write
        // and the later read would key two different records.
        std::fs::create_dir_all(&project).unwrap();
        // #12488: a launched project, so its missing style is a real gap.
        seed_record_without_style(&paths);
        let _env = EnvVarGuard::set("CLAUDE_CONFIG_DIR", &config_dir);

        let check = check_deployment_completeness(&paths);
        assert_eq!(
            check.status,
            CheckStatus::Fail,
            "message: {}",
            check.message
        );
        // #12077: an absent project file is no gap of its own; the style it
        // would carry is.
        assert!(
            check.message.contains("no outputStyle"),
            "{}",
            check.message
        );
    }

    /// A launch record for `paths`' project with no `outputStyle` (#12488).
    fn seed_record_without_style(paths: &FrameworkPaths) {
        crate::core::session_launch::set_launch_key(
            &paths.claude_home_dir(),
            "autoMemoryEnabled",
            serde_json::json!(false),
        )
        .unwrap();
    }

    /// Why: #12488 — after a fresh `tctl install` the row failed on `no
    /// outputStyle` though no session had launched to set one.
    /// What: deployed manifests, no settings file and no launch record pass.
    /// Test: This is the test.
    #[serial_test::serial]
    #[test]
    fn deployment_check_passes_a_fresh_home_with_no_launch_record_12488() {
        let _env = EnvVarGuard::unset("CLAUDE_CONFIG_DIR");
        let tmp = tempfile::tempdir().unwrap();
        let mut paths = FrameworkPaths::under(tmp.path());
        paths.trusty_mpm_root = None;
        seed_manifests(&paths);

        let check = check_deployment_completeness(&paths);
        assert_eq!(check.status, CheckStatus::Ok, "message: {}", check.message);
        assert!(
            check
                .message
                .contains(crate::core::deploy_validate::OUTPUT_STYLE_AT_FIRST_LAUNCH),
            "{}",
            check.message
        );
    }

    /// Why: #12488 — on a fresh HOME no doctor row may warn or fail because
    /// no session has launched to set the output style yet.
    /// What: a never-launched HOME (deployed manifests, no settings file, no
    /// launch record), checked from that HOME as `tm doctor` is: the
    /// `deployment`, `output_style`, `output_style_staleness` and
    /// `output_style_legacy_ids` rows are neither `Warn` nor `Fail`, and the
    /// two rows that read the style carry the first-launch note.
    /// Test: This is the test.
    #[serial_test::serial]
    #[test]
    fn no_doctor_row_warns_on_a_never_launched_home_12488() {
        use super::super::doctor_output_style::{
            check_output_style, check_output_style_legacy_ids, check_output_style_staleness,
        };
        let _env = EnvVarGuard::unset("CLAUDE_CONFIG_DIR");
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let mut paths = FrameworkPaths::under(home);
        paths.trusty_mpm_root = None;
        seed_manifests(&paths);
        assert!(
            !crate::core::session_launch::launch_keys_record_path(home).exists(),
            "the fixture has no launch record"
        );

        let note = crate::core::deploy_validate::OUTPUT_STYLE_AT_FIRST_LAUNCH;
        let deployment = check_deployment_completeness(&paths);
        let output_style = check_output_style(Some(home), home);
        for check in [&deployment, &output_style] {
            assert!(
                check.message.contains(note),
                "{}: {}",
                check.name,
                check.message
            );
        }
        let rows = [
            deployment,
            output_style,
            check_output_style_staleness(Some(home), home, &paths),
            check_output_style_legacy_ids(Some(home), home),
        ];
        for check in &rows {
            assert!(
                !matches!(check.status, CheckStatus::Warn | CheckStatus::Fail),
                "{} is {:?}: {}",
                check.name,
                check.status,
                check.message
            );
        }
    }

    /// Why: #12488 Fail-Open Check — a launched project missing its style
    /// still fails and names the repair.
    /// What: a launch record with no `outputStyle` fails the row.
    /// Test: This is the test.
    #[serial_test::serial]
    #[test]
    fn deployment_check_fails_a_launch_record_without_output_style_12488() {
        let _env = EnvVarGuard::unset("CLAUDE_CONFIG_DIR");
        let tmp = tempfile::tempdir().unwrap();
        let mut paths = FrameworkPaths::under(tmp.path());
        paths.trusty_mpm_root = None;
        seed_manifests(&paths);
        seed_record_without_style(&paths);

        let check = check_deployment_completeness(&paths);
        assert_eq!(check.status, CheckStatus::Fail, "{}", check.message);
        assert!(
            check.message.contains("no outputStyle"),
            "{}",
            check.message
        );
        assert!(
            check.message.contains("tm validate --repair"),
            "{}",
            check.message
        );
    }

    #[serial_test::serial]
    #[test]
    fn deployment_check_fail_lists_gaps() {
        // A totally unprovisioned workspace (no manifests, no settings.json)
        // must Fail and name the gaps in the message.
        let _env = EnvVarGuard::unset("CLAUDE_CONFIG_DIR");
        let tmp = tempfile::tempdir().unwrap();
        let mut paths = FrameworkPaths::under(tmp.path());
        paths.trusty_mpm_root = None;

        let check = check_deployment_completeness(&paths);
        assert_eq!(check.status, CheckStatus::Fail);
        assert!(check.message.contains("agent ownership manifest"));
        assert!(check.message.contains("tm validate --repair"));
    }
}
