//! Tests for `deploy_validate` — split out to keep `mod.rs` under the
//! 500-line production SLOC cap enforced by `scripts/check_line_cap.sh`.
//!
//! Why: `mod.rs`'s inline `#[cfg(test)] mod tests { ... }` block pushed the
//! file to 549 SLOC once the #3556 `AgentFrontmatterInvalid` probe and its
//! two regression tests landed; the cap counts by filename pattern, not by
//! `#[cfg(test)]`, so an inline test module still counts against the 500 prod
//! cap. Extracted verbatim (behavior-preserving, no logic changes) following
//! the same `builder.rs`/`builder_tests.rs` and `deployer.rs`/`deployer_tests.rs`
//! split precedent already established in `trusty-agents-common`.
//! What: every unit test for [`super::validate_workspace`] and
//! [`super::validate_and_repair`] — the agent/skill/settings gap probes, the
//! #2171 expected-set fallback tiers, the #3556 strict-frontmatter probe, and
//! the repair round-trip.
//! Test: this file IS the test module for `deploy_validate`; run with
//! `cargo test -p trusty-mpm -- core::deploy_validate`.

use super::*;
use tempfile::TempDir;

/// The production entry point, with a stable hook binary pinned for every case
/// in this file.
///
/// Why (#7244): the repair pipeline writes the project's hooks, which refuses a
/// build-artifact binary — and a test process is one. A CI runner has no
/// installed `tm` for the PATH fallback, so `HooksMissing` stayed a gap and a
/// repair could never report complete.
/// What: shadows [`super::validate_and_repair`] with the identical signature,
/// delegating to [`super::repair_with`] with
/// [`crate::test_support::STABLE_HOOK_EXE`], the process home, and no config
/// dir — #9846: an ambient `CLAUDE_CONFIG_DIR` must not become the user tier
/// these `$HOME`-guarded cases write.
/// Test: `repair_closes_gaps_on_incomplete_workspace`.
fn validate_and_repair(
    fw: &FrameworkPaths,
    workspace: &Path,
    repo_url: Option<&str>,
) -> RepairOutcome {
    super::repair_with(
        fw,
        workspace,
        repo_url,
        Some(Path::new(crate::test_support::STABLE_HOOK_EXE)),
        dirs::home_dir().as_deref(),
        None,
        false,
    )
}

/// RAII guard restoring `$HOME` on drop (including panic) — mirrors the
/// identical pattern in `core::standalone::load::tests::HomeGuard` and
/// `session_launch::tests::EnvVarGuard`.
///
/// Why (#3965): [`validate_and_repair`] falls through to
/// `session_launch::prepare_session_with_repo_url`, which seeds
/// `$HOME/.claude.json` via the REAL process `$HOME` (`preseed_workspace_trust_home`),
/// not via the `fw`/`workspace` parameters this function takes. Pairs with
/// `#[serial_test::serial]` so this can never write into the operator's real
/// `~/.claude.json` or race a sibling test doing the same.
/// Test: used by `repair_closes_gaps_on_incomplete_workspace`.
struct HomeGuard(Option<String>);
impl Drop for HomeGuard {
    fn drop(&mut self) {
        // SAFETY: paired with `#[serial_test::serial]` — no other thread
        // reads/writes the environment concurrently.
        match self.0 {
            Some(ref p) => unsafe { std::env::set_var("HOME", p) },
            None => unsafe { std::env::remove_var("HOME") },
        }
    }
}

/// Build a hermetic `FrameworkPaths` whose SOURCE dirs are seeded and
/// whose `trusty_mpm_root` is forced to `None`, mirroring the pattern
/// `doctor_fs_checks.rs` uses so the resolution never escapes the temp dir
/// into the real checkout the test binary happens to run inside.
fn hermetic_paths(base: &Path) -> FrameworkPaths {
    let mut fw = FrameworkPaths::under(base);
    fw.trusty_mpm_root = None;
    fw
}

fn seed_agent_source(fw: &FrameworkPaths, names: &[&str]) {
    std::fs::create_dir_all(&fw.agents).unwrap();
    for name in names {
        std::fs::write(
            fw.agents.join(format!("{name}.md")),
            format!("---\nname: {name}\ndescription: d\n---\n\nBody.\n"),
        )
        .unwrap();
    }
}

/// The tier bundled skills actually deploy to since #6586 — the managed config
/// dir's `skills` sibling, which is what `validate_skills` probes.
///
/// Why: these fixtures used to build "a complete workspace" by writing the
/// bundled roster into `fw.claude_skills_dir()`. Bundled skills are user-tier
/// only now, so that directory is no longer where completeness is decided.
fn managed_skills_dir(fw: &FrameworkPaths) -> std::path::PathBuf {
    fw.skill_deploy_dir()
}

fn seed_skill_source(fw: &FrameworkPaths, names: &[&str]) {
    std::fs::create_dir_all(&fw.skills).unwrap();
    for name in names {
        std::fs::write(fw.skills.join(format!("{name}.md")), "skill body").unwrap();
    }
}

fn write_settings(fw: &FrameworkPaths, json: &str) {
    let claude_dir = fw.claude_home_dir().join(".claude");
    std::fs::create_dir_all(&claude_dir).unwrap();
    std::fs::write(claude_dir.join("settings.json"), json).unwrap();
}

fn deploy_style_file(fw: &FrameworkPaths) {
    let style_dir = fw.claude_home_dir().join(".claude").join("output-styles");
    std::fs::create_dir_all(&style_dir).unwrap();
    let default = OUTPUT_STYLES[0];
    std::fs::write(
        style_dir.join(default.file_name),
        default.content(crate::core::content_source::test_support::rc()),
    )
    .unwrap();
}

/// A minimal, deterministic agent-manifest entry for the entries the
/// #2171 fallback tests record directly (no real deploy pipeline run).
fn sample_agent_entry(source_name: &str) -> crate::core::agent_manifest::ManifestEntry {
    crate::core::agent_manifest::ManifestEntry {
        source_chain: vec![source_name.to_string()],
        checksum: agent_manifest::checksum("agent"),
        deployed_at: "2026-01-01T00:00:00Z".to_string(),
        origin: crate::core::agent_manifest::Origin::Bundled,
    }
}

/// A fully-provisioned workspace matching everything `prepare_session`
/// would have written, used as the positive-path baseline every negative
/// test starts from and mutates one field of.
fn fully_provisioned(base: &Path) -> FrameworkPaths {
    let fw = hermetic_paths(base);
    seed_agent_source(&fw, &["engineer", "BASE-AGENT"]);
    seed_skill_source(&fw, &["tm-doctor"]);

    let agents_dir = fw.agent_deploy_dir();
    std::fs::create_dir_all(&agents_dir).unwrap();
    // #3556: deployed fixtures must carry real (valid) frontmatter now
    // that `validate_agents` strict-YAML-checks every present file —
    // a bare content string with no frontmatter at all is itself a gap.
    std::fs::write(
        agents_dir.join("engineer.md"),
        "---\nname: engineer\n---\n\nagent\n",
    )
    .unwrap();
    std::fs::write(
        agents_dir.join("BASE-AGENT.md"),
        "---\nname: base-agent\n---\n\nbase\n",
    )
    .unwrap();
    AgentManifest::default().save(&agents_dir).unwrap();

    let skills_dir = managed_skills_dir(&fw);
    std::fs::create_dir_all(skills_dir.join("tm-doctor")).unwrap();
    std::fs::write(skills_dir.join("tm-doctor").join("SKILL.md"), "skill").unwrap();
    crate::core::skill_manifest::SkillManifest::default()
        .save(&skills_dir)
        .unwrap();

    deploy_style_file(&fw);
    write_settings(
        &fw,
        r#"{"outputStyle": "trusty-mpm", "hooks": {"SessionStart": []}}"#,
    );
    fw
}

#[test]
fn validate_complete_workspace_has_no_gaps() {
    let tmp = TempDir::new().unwrap();
    let fw = fully_provisioned(tmp.path());
    let report = validate_workspace(&fw);
    assert!(
        report.is_complete(),
        "expected no gaps, got: {:?}",
        report.gaps
    );
}

#[test]
fn validate_filtered_but_manifest_matching_workspace_has_no_gaps() {
    // #2171: a workspace provisioned from a FILTERED per-project roster
    // (a project manifest override excludes the generic `engineer`
    // catch-all; only `rust-engineer` is deployed, matching its own
    // ownership manifest exactly) must validate COMPLETE. The pre-fix
    // validator diffed against the unconditional full bundled roster and
    // falsely reported `engineer` missing even though it was never
    // supposed to be deployed here.
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let mut fw = FrameworkPaths::for_managed_project(tmp.path(), &workspace);
    fw.trusty_mpm_root = None;

    seed_agent_source(&fw, &["engineer", "rust-engineer"]);
    seed_skill_source(&fw, &["tm-doctor"]);

    // #4832: the project manifest layer lives in `.trusty-mpm/framework/`.
    let manifest_dir = workspace.join(".trusty-mpm").join("framework");
    std::fs::create_dir_all(&manifest_dir).unwrap();
    std::fs::write(
        manifest_dir.join("manifest.toml"),
        "[agents]\nexclude = [\"engineer\"]\n",
    )
    .unwrap();

    let agents_dir = fw.agent_deploy_dir();
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::write(
        agents_dir.join("rust-engineer.md"),
        "---\nname: rust-engineer\n---\n\nagent\n",
    )
    .unwrap();
    let mut agent_manifest = AgentManifest::default();
    agent_manifest.managed.insert(
        "rust-engineer.md".to_string(),
        sample_agent_entry("rust-engineer"),
    );
    agent_manifest.save(&agents_dir).unwrap();

    let skills_dir = managed_skills_dir(&fw);
    std::fs::create_dir_all(skills_dir.join("tm-doctor")).unwrap();
    std::fs::write(skills_dir.join("tm-doctor").join("SKILL.md"), "skill").unwrap();
    crate::core::skill_manifest::SkillManifest::default()
        .save(&skills_dir)
        .unwrap();

    deploy_style_file(&fw);
    write_settings(
        &fw,
        r#"{"outputStyle": "trusty-mpm", "hooks": {"SessionStart": []}}"#,
    );

    let report = validate_workspace(&fw);
    assert!(
        report.is_complete(),
        "filtered-but-complete workspace must validate as complete, got: {:?}",
        report.gaps
    );
}

#[test]
fn validate_entry_missing_on_disk_but_in_manifest_is_still_a_gap() {
    // The plan's bundled source directory is unpopulated (a binary-only
    // install with no `framework/agents` yet), so expected-set resolution
    // falls through to tier (b): the workspace's own deployed manifest.
    // An entry the manifest claims to manage but which is NOT actually
    // present on disk must still be reported — the fallback must never
    // suppress a genuine gap, and an entry that IS on disk must not be
    // falsely flagged.
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let mut fw = FrameworkPaths::for_managed_project(tmp.path(), &workspace);
    fw.trusty_mpm_root = None;
    // No seed_agent_source call — the plan's bundled source stays empty.

    let agents_dir = fw.agent_deploy_dir();
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::write(agents_dir.join("rust-engineer.md"), "agent").unwrap();
    let mut agent_manifest = AgentManifest::default();
    agent_manifest.managed.insert(
        "rust-engineer.md".to_string(),
        sample_agent_entry("rust-engineer"),
    );
    agent_manifest.managed.insert(
        "python-engineer.md".to_string(),
        sample_agent_entry("python-engineer"),
    );
    agent_manifest.save(&agents_dir).unwrap();

    let report = validate_workspace(&fw);
    assert!(
        report
            .gaps
            .contains(&DeploymentGap::AgentMissing("python-engineer".to_string())),
        "manifest-recorded entry missing on disk must still be reported, got: {:?}",
        report.gaps
    );
    assert!(
        !report
            .gaps
            .contains(&DeploymentGap::AgentMissing("rust-engineer".to_string())),
        "the entry that IS on disk must not be falsely reported missing, got: {:?}",
        report.gaps
    );
}

#[test]
fn validate_stale_broken_frontmatter_is_a_gap() {
    // Issue #3556: a deployed agent that predates the quote-on-emit
    // composer fix — its `description:` is an unquoted plain scalar
    // containing a colon — must be surfaced as a gap even though the
    // FILE is present (the pre-#3556 validator only checked existence,
    // so this reproduced-in-production case slipped through silently).
    let tmp = TempDir::new().unwrap();
    let fw = fully_provisioned(tmp.path());
    std::fs::write(
        fw.agent_deploy_dir().join("engineer.md"),
        "---\nname: engineer\ndescription: Rust 2024 edition specialist: memory-safe systems\n---\n\nBody.\n",
    )
    .unwrap();

    let report = validate_workspace(&fw);
    assert!(
        report.gaps.iter().any(|g| matches!(
            g,
            DeploymentGap::AgentFrontmatterInvalid(name, _) if name == "engineer"
        )),
        "expected an AgentFrontmatterInvalid gap for `engineer`, got: {:?}",
        report.gaps
    );
}

#[test]
fn validate_well_formed_agent_is_not_flagged() {
    // Negative case for the #3556 probe: a deployed agent whose
    // description contains a colon but is PROPERLY quoted must not be
    // flagged — the check is strict-YAML-validity, not "no colons
    // allowed".
    let tmp = TempDir::new().unwrap();
    let fw = fully_provisioned(tmp.path());
    std::fs::write(
        fw.agent_deploy_dir().join("engineer.md"),
        "---\nname: engineer\ndescription: \"Rust 2024 edition specialist: memory-safe systems\"\n---\n\nBody.\n",
    )
    .unwrap();

    let report = validate_workspace(&fw);
    assert!(
        !report
            .gaps
            .iter()
            .any(|g| matches!(g, DeploymentGap::AgentFrontmatterInvalid(..))),
        "properly quoted frontmatter must not be flagged, got: {:?}",
        report.gaps
    );
}

#[test]
fn validate_missing_agent_manifest_is_a_gap() {
    let tmp = TempDir::new().unwrap();
    let fw = fully_provisioned(tmp.path());
    std::fs::remove_file(fw.agent_deploy_dir().join(agent_manifest::MANIFEST_FILE)).unwrap();
    let report = validate_workspace(&fw);
    assert!(report.gaps.contains(&DeploymentGap::AgentManifestMissing));
}

#[test]
fn validate_missing_agent_is_a_gap() {
    let tmp = TempDir::new().unwrap();
    let fw = fully_provisioned(tmp.path());
    std::fs::remove_file(fw.agent_deploy_dir().join("engineer.md")).unwrap();
    let report = validate_workspace(&fw);
    assert!(
        report
            .gaps
            .contains(&DeploymentGap::AgentMissing("engineer".to_string()))
    );
}

#[test]
fn validate_missing_skill_manifest_is_a_gap() {
    let tmp = TempDir::new().unwrap();
    let fw = fully_provisioned(tmp.path());
    std::fs::remove_file(managed_skills_dir(&fw).join(skill_manifest::SKILL_MANIFEST_FILE))
        .unwrap();
    let report = validate_workspace(&fw);
    assert!(report.gaps.contains(&DeploymentGap::SkillManifestMissing));
}

#[test]
fn validate_missing_skill_is_a_gap() {
    let tmp = TempDir::new().unwrap();
    let fw = fully_provisioned(tmp.path());
    std::fs::remove_dir_all(managed_skills_dir(&fw).join("tm-doctor")).unwrap();
    let report = validate_workspace(&fw);
    assert!(
        report
            .gaps
            .contains(&DeploymentGap::SkillMissing("tm-doctor".to_string()))
    );
}

/// #12077: a launch writes no key into the project file, so an absent file is
/// no gap of its own; only the `outputStyle` it would have carried is.
/// #12488: with a launch record present, so the missing style is a real gap.
#[test]
fn an_absent_settings_file_is_not_a_gap_12077() {
    let tmp = TempDir::new().unwrap();
    let fw = fully_provisioned(tmp.path());
    std::fs::remove_file(fw.claude_home_dir().join(".claude").join("settings.json")).unwrap();
    seed_record_without_style(&fw);
    let report = validate_workspace(&fw);
    assert_eq!(report.gaps, vec![DeploymentGap::OutputStyleKeyMissing]);
}

#[test]
fn validate_missing_output_style_key_is_a_gap() {
    let tmp = TempDir::new().unwrap();
    let fw = fully_provisioned(tmp.path());
    write_settings(&fw, r#"{"hooks": {"SessionStart": []}}"#);
    // #12488: a launched project, so the missing key is a real gap.
    seed_record_without_style(&fw);
    let report = validate_workspace(&fw);
    assert!(report.gaps.contains(&DeploymentGap::OutputStyleKeyMissing));
}

#[test]
fn validate_unknown_output_style_id_is_a_gap() {
    let tmp = TempDir::new().unwrap();
    let fw = fully_provisioned(tmp.path());
    write_settings(
        &fw,
        r#"{"outputStyle": "claude_mpm", "hooks": {"SessionStart": []}}"#,
    );
    let report = validate_workspace(&fw);
    assert!(report.gaps.contains(&DeploymentGap::OutputStyleUnknownId(
        "claude_mpm".to_string()
    )));
}

#[test]
fn validate_output_style_file_missing_is_a_gap() {
    let tmp = TempDir::new().unwrap();
    let fw = fully_provisioned(tmp.path());
    let style_dir = fw.claude_home_dir().join(".claude").join("output-styles");
    std::fs::remove_dir_all(&style_dir).unwrap();
    let report = validate_workspace(&fw);
    assert!(report.gaps.contains(&DeploymentGap::OutputStyleFileMissing(
        "trusty-mpm".to_string()
    )));
}

/// #12077 part 4c: a project file owes tm no hook, so a hookless settings
/// file is complete — the `HooksMissing` gap whose repair wrote hooks back on
/// every boot reconcile is retired.
#[test]
fn a_hookless_settings_file_is_not_a_gap_12077() {
    let tmp = TempDir::new().unwrap();
    let fw = fully_provisioned(tmp.path());
    write_settings(&fw, r#"{"outputStyle": "trusty-mpm"}"#);
    let report = validate_workspace(&fw);
    assert!(report.is_complete(), "{:?}", report.gaps);
}

#[test]
fn describe_is_non_empty_for_every_variant() {
    let gaps = [
        DeploymentGap::AgentManifestMissing,
        DeploymentGap::AgentManifestCorrupt("bad".to_string()),
        DeploymentGap::AgentMissing("engineer".to_string()),
        DeploymentGap::AgentFrontmatterInvalid("engineer".to_string(), "bad".to_string()),
        DeploymentGap::SkillManifestMissing,
        DeploymentGap::SkillMissing("tm-doctor".to_string()),
        DeploymentGap::SettingsMissing,
        DeploymentGap::SettingsMalformed("bad json".to_string()),
        DeploymentGap::OutputStyleKeyMissing,
        DeploymentGap::LaunchSettingsRecordUnreadable("bad".to_string()),
        DeploymentGap::OutputStyleUnknownId("x".to_string()),
        DeploymentGap::OutputStyleFileMissing("x".to_string()),
    ];
    for gap in gaps {
        assert!(!gap.describe().is_empty());
    }
}

#[test]
fn repair_is_a_noop_on_already_complete_workspace() {
    let tmp = TempDir::new().unwrap();
    let fw = fully_provisioned(tmp.path());
    let outcome = validate_and_repair(&fw, &fw.claude_home_dir(), None);
    assert!(!outcome.repaired);
    assert!(outcome.is_complete());
    assert_eq!(outcome.before, outcome.after);
}

#[test]
#[serial_test::serial]
fn repair_closes_gaps_on_incomplete_workspace() {
    // Seed only the framework SOURCE roster (what `prepare_session_inner`
    // would deploy from) but leave the workspace `.claude/` entirely
    // unprovisioned — the exact "spawned with an incomplete payload"
    // scenario #2158 describes. The repair path must deploy everything
    // and leave the workspace complete.
    // #3965: `#[serial]` + `$HOME` override — see `HomeGuard` above.
    let fake_home = TempDir::new().unwrap();
    let _home_guard = {
        let prior = std::env::var("HOME").ok();
        // SAFETY: serialized via `#[serial_test::serial]`.
        unsafe { std::env::set_var("HOME", fake_home.path()) };
        HomeGuard(prior)
    };
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let fw = FrameworkPaths::for_managed_project(tmp.path(), &workspace);
    let mut fw = fw;
    fw.trusty_mpm_root = None;
    seed_agent_source(&fw, &["engineer"]);
    seed_skill_source(&fw, &["tm-doctor"]);

    let before = validate_workspace(&fw);
    assert!(!before.is_complete(), "expected gaps before repair");

    let outcome = validate_and_repair(&fw, &workspace, None);
    assert!(outcome.repaired);
    assert!(
        outcome.is_complete(),
        "expected repair to close every gap, remaining: {:?}",
        outcome.after.gaps
    );
}

#[test]
#[serial_test::serial]
fn repair_is_not_reported_when_the_pipeline_fails_fatally() {
    // Why (#4781): `repaired` was set unconditionally on the repair path, so a
    // repair that was REFUSED still reported `repaired: true` next to a
    // `repair_error` — a caller reading the flag alone concluded the workspace
    // had been fixed while it was left exactly as broken as it was found.
    //
    // FIXTURE: the same one `prepare_session_refuses_when_the_instructions_cannot_be_built`
    // uses — a directory planted where `<workspace>/CLAUDE.md` goes, so the
    // instruction pipeline's load-or-create step fails and
    // `prepare_session_with_repo_url` returns the fatal `PrepError::Instructions`
    // (#4752) before settings/output-style/hooks are ever written.
    // #3965: `#[serial]` + `$HOME` override — see `HomeGuard` above.
    let fake_home = TempDir::new().unwrap();
    let _home_guard = {
        let prior = std::env::var("HOME").ok();
        // SAFETY: serialized via `#[serial_test::serial]`.
        unsafe { std::env::set_var("HOME", fake_home.path()) };
        HomeGuard(prior)
    };
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let mut fw = FrameworkPaths::for_managed_project(tmp.path(), &workspace);
    fw.trusty_mpm_root = None;
    seed_agent_source(&fw, &["engineer"]);
    seed_skill_source(&fw, &["tm-doctor"]);
    std::fs::create_dir_all(workspace.join("CLAUDE.md"))
        .expect("plant a directory where CLAUDE.md goes");
    // #12488: a launched project (a record without `outputStyle`), so the
    // missing style is a real gap the refused repair must leave standing; with
    // no record it is only the never-launched note.
    seed_record_without_style(&fw);

    assert!(
        !validate_workspace(&fw).is_complete(),
        "fixture must start incomplete so the repair path runs"
    );

    let outcome = validate_and_repair(&fw, &workspace, None);

    assert!(
        outcome.repair_error.is_some(),
        "the planted directory must make the repair pipeline fail"
    );
    assert!(
        !outcome.is_complete(),
        "a refused repair leaves gaps, remaining: {:?}",
        outcome.after.gaps
    );
    assert!(
        !outcome.repaired,
        "a repair that failed fatally must NOT report repaired: true (error was {:?})",
        outcome.repair_error
    );
}

#[test]
#[serial_test::serial]
fn repair_closes_a_managed_tier_bundled_skill_gap() {
    // Why (#6586): the probe and the repair had to move to the same tier in one
    // step, and this test is what proves they arrived. `validate_skills` reads
    // `fw.skill_deploy_dir()` — the managed user tier, where bundled skills live
    // since the 2026-09-01 owner ruling. `validate_and_repair` repairs by
    // calling `session_launch::prepare_session_with_repo_url`, which until #6586
    // wrote only the project tier. Probe one tier, repair another, and every gap
    // the probe reports is unrepairable: the daemon's spawn gate re-runs the
    // repair on every launch and never converges.
    //
    // FIXTURE: a workspace complete in every other respect with exactly the
    // managed-tier bundled skill removed, so the gap under test is the only one
    // and a green result cannot come from some other probe passing.
    // #3965: `#[serial]` + `$HOME` override — see `HomeGuard` above.
    let fake_home = TempDir::new().unwrap();
    let _home_guard = {
        let prior = std::env::var("HOME").ok();
        // SAFETY: serialized via `#[serial_test::serial]`.
        unsafe { std::env::set_var("HOME", fake_home.path()) };
        HomeGuard(prior)
    };
    let tmp = TempDir::new().unwrap();
    let fw = fully_provisioned(tmp.path());
    let workspace = fw.claude_home_dir();
    assert!(
        validate_workspace(&fw).is_complete(),
        "fixture precondition: the workspace starts complete"
    );

    std::fs::remove_dir_all(fw.skill_deploy_dir().join("tm-doctor")).unwrap();

    let before = validate_workspace(&fw);
    assert_eq!(
        before.gaps,
        vec![DeploymentGap::SkillMissing("tm-doctor".to_string())],
        "removing the managed-tier copy must be the ONLY gap reported"
    );

    let outcome = validate_and_repair(&fw, &workspace, None);

    assert!(
        outcome.repaired,
        "the repair must close a managed-tier skill gap (error: {:?}, remaining: {:?})",
        outcome.repair_error, outcome.after.gaps
    );
    assert!(outcome.is_complete(), "remaining: {:?}", outcome.after.gaps);
    assert!(
        fw.skill_deploy_dir()
            .join("tm-doctor")
            .join("SKILL.md")
            .is_file(),
        "the repair must rewrite the skill at the managed tier: {}",
        fw.skill_deploy_dir().display()
    );
    assert!(
        !fw.claude_skills_dir().join("tm-doctor").exists(),
        "the repair must not put a bundled skill back in the project tier"
    );
}

#[test]
fn a_stray_project_tier_bundled_skill_does_not_satisfy_completeness() {
    // Why (#6586): an older binary deployed every bundled skill to the project's
    // own `.claude/skills/` as well. Those copies are frozen — no deploy reaches
    // them any more — so counting one as "the skill is deployed" would report a
    // workspace complete while the tier that actually loads holds nothing. `tm
    // doctor`'s `skill_project_tier` check reports the stray; completeness must
    // keep reading only the managed tier.
    let tmp = TempDir::new().unwrap();
    let fw = fully_provisioned(tmp.path());
    std::fs::remove_dir_all(fw.skill_deploy_dir().join("tm-doctor")).unwrap();

    // Plant the stray exactly where the pre-#6586 deploy would have left it.
    let stray = fw.claude_skills_dir().join("tm-doctor");
    std::fs::create_dir_all(&stray).unwrap();
    std::fs::write(stray.join("SKILL.md"), "frozen copy from an older install").unwrap();

    let report = validate_workspace(&fw);
    assert!(
        report
            .gaps
            .contains(&DeploymentGap::SkillMissing("tm-doctor".to_string())),
        "a stray project-tier copy must not satisfy completeness, gaps: {:?}",
        report.gaps
    );
}

/// THE #8436 REPAIR REGRESSION TEST — the repair path writes auto memory off.
///
/// Why: the daemon's spawn gate re-runs the whole preparation pipeline as its
/// repair step. Under the retired #7685 fallback that repair wrote
/// `autoMemoryEnabled: true` whenever trusty-memory was down; auto memory is now
/// off for every session (Bob Db0 Q5a, 2026-10-14), so a repair with
/// trusty-memory down must leave `false` too.
/// What: the `repair_closes_gaps_on_incomplete_workspace` fixture (framework
/// SOURCE roster seeded, workspace `.claude/` empty) repaired through
/// [`super::validate_and_repair_under`] with trusty-memory's socket pointed at a
/// path nothing listens on, then the project-tier key read back.
/// Test: itself.
#[test]
#[serial_test::serial]
fn repair_writes_auto_memory_off() {
    // #3965: `#[serial]` + `$HOME` override — see `HomeGuard` above.
    let fake_home = TempDir::new().unwrap();
    let socket = fake_home.path().join("no-trusty-memory.sock");
    let _home_guard = {
        let prior = std::env::var("HOME").ok();
        // SAFETY: serialized via `#[serial_test::serial]`.
        unsafe { std::env::set_var("HOME", fake_home.path()) };
        HomeGuard(prior)
    };
    let _memory_guard = crate::secret_source::test_env::EnvVarGuard::set(
        trusty_common::memory_rpc::TRUSTY_MEMORY_SOCKET_ENV,
        &socket,
    );
    let base = TempDir::new().unwrap();
    let workspace = base.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let mut fw = FrameworkPaths::for_managed_project(base.path(), &workspace);
    fw.trusty_mpm_root = None;
    seed_agent_source(&fw, &["engineer"]);
    seed_skill_source(&fw, &["tm-doctor"]);
    assert!(
        !validate_workspace(&fw).is_complete(),
        "fixture must start incomplete so the repair pipeline runs"
    );

    super::validate_and_repair_under(&fw, &workspace, None, Some(fake_home.path()), None);

    // #12127: auto memory rides the launch's `--settings` flag tier.
    let value = crate::core::session_launch::effective_settings(&workspace);
    // #8436: auto-memory off for every session (Bob Db0 Q5a, 2026-10-14).
    assert_eq!(
        value["autoMemoryEnabled"],
        serde_json::json!(false),
        "a repair with trusty-memory down must still turn auto memory OFF"
    );
}

/// #9846: with a Claude config dir named, the repair's user-tier writes land in
/// it and the home's `.claude` / `.claude.json` stay untouched.
///
/// Why: `tm validate --repair` joined the statusLine seed, the trust seed and
/// the legacy-hook strip onto `$HOME`, while Claude Code reads its user tier
/// from `CLAUDE_CONFIG_DIR` — so the operator's sessions never got the
/// statusLine and legacy global hooks there were never stripped.
/// What: the `repair_writes_auto_memory_off` fixture plus a legacy
/// `trusty-memory` hook seeded in the config dir's `settings.json`, repaired
/// through [`super::repair_with`] with one temp dir as the home and another as
/// the config dir. Both are arguments; no process environment is written.
/// Test: itself.
#[test]
fn repair_writes_the_user_tier_under_claude_config_dir() {
    let home = TempDir::new().unwrap();
    let config_dir = TempDir::new().unwrap();
    let user_settings = config_dir.path().join("settings.json");
    std::fs::write(
        &user_settings,
        // #12077 row 11: the strip removes only a group equal to the one tm wrote,
        // `timeout` included.
        r#"{"hooks":{"Stop":[{"matcher":"","hooks":[{"type":"command","command":"trusty-memory hooks fire claude.stop","timeout":60}]}]}}"#,
    )
    .unwrap();
    let base = TempDir::new().unwrap();
    let workspace = base.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let mut fw = FrameworkPaths::for_managed_project(base.path(), &workspace);
    fw.trusty_mpm_root = None;
    seed_agent_source(&fw, &["engineer"]);
    seed_skill_source(&fw, &["tm-doctor"]);
    assert!(
        !validate_workspace(&fw).is_complete(),
        "fixture must start incomplete so the repair pipeline runs"
    );

    super::repair_with(
        &fw,
        &workspace,
        None,
        Some(Path::new(crate::test_support::STABLE_HOOK_EXE)),
        Some(home.path()),
        Some(config_dir.path()),
        false,
    );

    let settings: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&user_settings).unwrap()).unwrap();
    // #12077: the `--settings` body carries tm's `statusLine`; no tier gets one.
    assert!(
        settings.get("statusLine").is_none(),
        "no statusLine may be seeded in the config dir: {settings}"
    );
    assert!(
        settings.get("hooks").and_then(|h| h.get("Stop")).is_none(),
        "the legacy trusty-memory hook in the config dir must be stripped: {settings}"
    );
    let claude_json = std::fs::read_to_string(config_dir.path().join(".claude.json"))
        .expect("the trust seed must land in <config_dir>/.claude.json");
    assert!(
        claude_json.contains("hasTrustDialogAccepted"),
        "the config dir's .claude.json must carry the trust seed: {claude_json}"
    );
    for stray in [".claude", ".claude.json"] {
        assert!(
            !home.path().join(stray).exists(),
            "nothing may be written to <home>/{stray} when a config dir is named"
        );
    }
}

/// #13351: `tm validate --repair` in a sandbox, with the caller's live
/// `CLAUDE_CONFIG_DIR`, leaves that dir byte-identical; an unknown sandbox dir
/// repairs nothing.
///
/// What: a temp "live" config dir seeded with a legacy `trusty-memory` hook,
/// repaired through [`super::repair_scoped`] under [`SandboxScope::Root`] with
/// a home outside the sandbox. Red before #13351 round 2: the repair passed
/// the raw `CLAUDE_CONFIG_DIR`, stripped the hook from the live
/// `settings.json` and wrote the trust seed to the live `.claude.json`. No env
/// is written.
/// Test: itself.
#[test]
fn a_sandboxed_repair_leaves_the_live_config_dir_byte_identical_13351() {
    use crate::core::launch_home::SandboxScope;
    let home = TempDir::new().unwrap();
    let live = TempDir::new().unwrap();
    let sandbox = TempDir::new().unwrap();
    let sandbox = std::fs::canonicalize(sandbox.path()).unwrap();
    let seeded = r#"{"hooks":{"Stop":[{"matcher":"","hooks":[{"type":"command","command":"trusty-memory hooks fire claude.stop","timeout":60}]}]}}"#;
    let live_settings = live.path().join("settings.json");
    std::fs::write(&live_settings, seeded).unwrap();
    let base = TempDir::new().unwrap();
    let workspace = base.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let mut fw = FrameworkPaths::for_managed_project(base.path(), &workspace);
    fw.trusty_mpm_root = None;
    seed_agent_source(&fw, &["engineer"]);
    seed_skill_source(&fw, &["tm-doctor"]);
    let exe = Some(Path::new(crate::test_support::STABLE_HOOK_EXE));
    let ambient = Some(live.path().to_path_buf());

    let scope = SandboxScope::Root(sandbox.clone());
    let outcome = super::repair_scoped(
        &fw,
        &workspace,
        None,
        exe,
        Some(home.path()),
        ambient.clone(),
        &scope,
    );
    assert!(outcome.attempted, "the fixture starts incomplete");
    assert_eq!(std::fs::read(&live_settings).unwrap(), seeded.as_bytes());
    assert!(
        !live.path().join(".claude.json").exists(),
        "no trust seed in the live dir"
    );
    let ours = scope.claude_config_dir().expect("a sandbox config dir");
    assert!(
        ours.join(".claude.json").exists(),
        "the trust seed lands in the sandbox"
    );

    // An unknown sandbox dir refuses: no prep, nothing written anywhere.
    let unresolved = SandboxScope::Unresolved("no data dir".to_owned());
    let outcome = super::repair_scoped(
        &fw,
        &workspace,
        None,
        exe,
        Some(home.path()),
        ambient,
        &unresolved,
    );
    assert!(
        !outcome.attempted && !outcome.repaired,
        "{:?}",
        outcome.repair_error
    );
    assert!(outcome.repair_error.is_some());
    assert_eq!(std::fs::read(&live_settings).unwrap(), seeded.as_bytes());
    assert!(!home.path().join(".claude.json").exists());
}

/// Every file under `dir`, with its bytes (#13351).
fn tree_bytes_13351(dir: &Path) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
    let mut out = std::collections::BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(cur) = stack.pop() {
        for path in std::fs::read_dir(&cur)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
        {
            if std::fs::symlink_metadata(&path).unwrap().is_dir() {
                stack.push(path);
            } else {
                out.insert(path.clone(), std::fs::read(&path).unwrap());
            }
        }
    }
    out
}

/// #13351: a sandboxed `tm validate --repair` deploys under the sandbox home,
/// so the whole real home — including the live claude-config dir nested under
/// it, as in production — is byte-identical afterwards.
///
/// What: `fw` is the layout `tm validate` builds from the real config base
/// (`for_managed_workspace_under(<home>, ..)`), and the live dir is
/// `<home>/.trusty-tools/trusty-mpm/claude-config`, also the ambient config
/// dir. Red before #13351 PR 2: [`super::repair_scoped`] repaired through that
/// `fw`, so it deployed `engineer` and `tm-doctor` into the live `agents/` and
/// `skills/`. No env is written.
/// Test: itself.
#[test]
fn a_sandboxed_repair_deploys_nothing_under_the_real_home_13351() {
    use crate::core::launch_home::SandboxScope;
    let home = TempDir::new().unwrap();
    let live = crate::core::trusty_tools_config::managed_claude_config_dir_at(home.path());
    for sub in ["agents", "skills/operator-skill"] {
        std::fs::create_dir_all(live.join(sub)).unwrap();
    }
    std::fs::write(live.join("agents/operator-agent.md"), "operator agent\n").unwrap();
    std::fs::write(
        live.join("skills/operator-skill/SKILL.md"),
        "operator skill\n",
    )
    .unwrap();
    std::fs::write(live.join("settings.json"), "{\"model\":\"opus\"}\n").unwrap();
    std::fs::write(live.join(".claude.json"), "{}\n").unwrap();
    let workspace = TempDir::new().unwrap();
    let mut fw = FrameworkPaths::for_managed_workspace_under(home.path(), workspace.path());
    fw.trusty_mpm_root = None;
    seed_agent_source(&fw, &["engineer"]);
    seed_skill_source(&fw, &["tm-doctor"]);
    // #13351: the whole real home, not only the claude-config subtree.
    let before = tree_bytes_13351(home.path());
    let sandbox = TempDir::new().unwrap();
    let sandbox = std::fs::canonicalize(sandbox.path()).unwrap();
    let scope = SandboxScope::Root(sandbox.clone());

    let outcome = super::repair_scoped(
        &fw,
        workspace.path(),
        None,
        Some(Path::new(crate::test_support::STABLE_HOOK_EXE)),
        Some(home.path()),
        Some(live.clone()),
        &scope,
    );
    assert!(outcome.attempted, "the sandbox starts incomplete");
    assert_eq!(
        tree_bytes_13351(home.path()),
        before,
        "the real home changed"
    );
    let ours = scope.claude_config_dir().expect("a sandbox config dir");
    assert!(
        ours.join(".claude.json").exists(),
        "the trust seed lands in the sandbox"
    );

    // `tm validate` resolves its layout first, so an unknown sandbox dir ends it here.
    let unresolved = SandboxScope::Unresolved("no data dir".to_owned());
    let refused = super::workspace_paths_in(workspace.path(), &unresolved);
    let why = refused.err().expect("an unknown sandbox dir is refused");
    assert!(why.contains("no data dir"), "{why}");
}

/// #13351: an `install.toml` in the sandbox home whose `config_dir` is outside
/// the sandbox repairs nothing: the refusal names that dir, and it is
/// byte-identical.
///
/// Red before the fix: the config base was taken unchecked, so the repair
/// deployed into the outside dir. No env is written.
/// Test: itself.
#[test]
fn a_sandboxed_repair_refuses_a_config_dir_outside_the_sandbox_13351() {
    use crate::core::launch_home::SandboxScope;
    let home = TempDir::new().unwrap();
    let live = TempDir::new().unwrap();
    let live = std::fs::canonicalize(live.path()).unwrap();
    std::fs::write(live.join("operator.txt"), "operator\n").unwrap();
    let workspace = TempDir::new().unwrap();
    // The sources sit in the outside dir, so an unchecked repair can deploy.
    let mut fw = FrameworkPaths::for_managed_workspace_under(&live, workspace.path());
    fw.trusty_mpm_root = None;
    seed_agent_source(&fw, &["engineer"]);
    seed_skill_source(&fw, &["tm-doctor"]);
    let before = tree_bytes_13351(&live);
    let sandbox = TempDir::new().unwrap();
    let sandbox = std::fs::canonicalize(sandbox.path()).unwrap();
    let tools = sandbox
        .join("home")
        .join(trusty_common::install_paths::TOOLS_DIR_NAME);
    std::fs::create_dir_all(&tools).unwrap();
    let install = format!("config_dir = {:?}\n", live.display().to_string());
    std::fs::write(tools.join("install.toml"), install).unwrap();

    let outcome = super::repair_scoped(
        &fw,
        workspace.path(),
        None,
        Some(Path::new(crate::test_support::STABLE_HOOK_EXE)),
        Some(home.path()),
        None,
        &SandboxScope::Root(sandbox),
    );
    assert_eq!(tree_bytes_13351(&live), before, "the outside dir changed");
    assert!(!outcome.attempted && !outcome.repaired);
    let why = outcome.repair_error.expect("the repair is refused");
    assert!(why.contains(&live.display().to_string()), "{why}");
}

// ---------------------------------------------------------------------------
// #12077 part 4c — no repair writes tm's hooks into the project file.
// ---------------------------------------------------------------------------

/// A settings file that will not parse is a FAIL, never "no gaps found".
///
/// Why (#7849 fail-open check): a file that never parsed must reach the
/// `SettingsMalformed` gap — treating an unreadable file as a complete one is
/// a silent pass.
/// Test: itself.
#[test]
fn a_malformed_settings_file_is_a_fail_not_a_silent_pass() {
    let tmp = TempDir::new().unwrap();
    let fw = fully_provisioned(tmp.path());
    write_settings(&fw, "{ not json");
    let report = validate_workspace(&fw);
    assert!(!report.is_complete(), "a malformed file is never complete");
    assert!(
        report
            .gaps
            .iter()
            .any(|g| matches!(g, DeploymentGap::SettingsMalformed(_))),
        "the parse failure must be named, got: {:?}",
        report.gaps
    );
}

/// #12077 part 4c (Q6): boot reconcile runs `validate_and_repair`; its repair
/// must never write tm's hooks into the project file, or it undoes 4c on
/// every daemon start.
/// Test: itself.
#[test]
#[serial_test::serial]
fn a_repair_never_writes_hooks_into_the_project_file_12077() {
    let fake_home = TempDir::new().unwrap();
    let _home_guard = {
        let prior = std::env::var("HOME").ok();
        // SAFETY: serialized via `#[serial_test::serial]`.
        unsafe { std::env::set_var("HOME", fake_home.path()) };
        HomeGuard(prior)
    };
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let mut fw = FrameworkPaths::for_managed_project(tmp.path(), &workspace);
    fw.trusty_mpm_root = None;
    seed_agent_source(&fw, &["engineer"]);
    seed_skill_source(&fw, &["tm-doctor"]);

    let outcome = validate_and_repair(&fw, &workspace, None);
    assert!(outcome.repair_error.is_none(), "{:?}", outcome.repair_error);
    for name in ["settings.json", "settings.local.json"] {
        let path = workspace.join(".claude").join(name);
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert!(value.get("hooks").is_none(), "{}: {value}", path.display());
    }
}

/// #12077: the pipeline writes no key into the project's settings file, so the
/// preview must not say it may rewrite one.
#[test]
fn the_repair_preview_names_no_project_settings_write_12077() {
    let text = RepairPlan::RerunPipeline.describe();
    assert!(!text.contains("settings.json"), "{text}");
}

/// #10425: the plan `--repair --dry-run` prints is the branch `repair_with`
/// takes; #12077 part 4c retired the hook-group resync.
#[test]
fn repair_plan_matches_the_branch_repair_takes() {
    let report = |gaps| ValidationReport {
        gaps,
        ..Default::default()
    };
    assert_eq!(report(vec![]).repair_plan(), RepairPlan::Nothing);
    assert_eq!(
        report(vec![DeploymentGap::SettingsMissing]).repair_plan(),
        RepairPlan::RerunPipeline
    );
    for plan in [RepairPlan::Nothing, RepairPlan::RerunPipeline] {
        assert!(!plan.describe().is_empty());
    }
}

// ---------------------------------------------------------------------------
// #12077 — `outputStyle` is delivered on the launch-settings record.
// ---------------------------------------------------------------------------

/// [`fully_provisioned`] with `outputStyle` only on the launch-settings record,
/// as a 4a launch leaves it: the settings file carries `hooks` and no style.
fn provisioned_with_record_style(base: &Path) -> FrameworkPaths {
    let fw = fully_provisioned(base);
    write_settings(&fw, r#"{"hooks": {"SessionStart": []}}"#);
    crate::core::session_launch::set_launch_key(
        &fw.claude_home_dir(),
        "outputStyle",
        serde_json::json!("trusty-mpm"),
    )
    .unwrap();
    fw
}

/// #12077 item 1: a style the record carries closes the key gap, so the
/// spawn gate and `tm validate --repair` stop looping on it.
#[test]
fn a_record_output_style_closes_the_key_gap_12077() {
    let tmp = TempDir::new().unwrap();
    let fw = provisioned_with_record_style(tmp.path());
    let report = validate_workspace(&fw);
    assert!(report.is_complete(), "{:?}", report.gaps);
}

/// #12077 item 1: the record's style still needs its file under
/// `output-styles/`.
#[test]
fn a_record_output_style_still_needs_its_style_file_12077() {
    let tmp = TempDir::new().unwrap();
    let fw = provisioned_with_record_style(tmp.path());
    std::fs::remove_dir_all(fw.claude_home_dir().join(".claude").join("output-styles")).unwrap();
    let report = validate_workspace(&fw);
    assert_eq!(
        report.gaps,
        vec![DeploymentGap::OutputStyleFileMissing(
            "trusty-mpm".to_string()
        )]
    );
}

/// #12077 item 1, Fail-Open Check: a record that cannot be read or parsed is a
/// gap naming the record, even when the settings file sets `outputStyle`.
#[test]
fn an_unreadable_launch_record_is_a_gap_never_a_pass_12077() {
    // A directory at the record path is the read-error arm; `{ not json` the
    // parse-error arm.
    for unreadable_as_dir in [false, true] {
        let tmp = TempDir::new().unwrap();
        let fw = fully_provisioned(tmp.path());
        let record = crate::core::session_launch::launch_keys_record_path(&fw.claude_home_dir());
        if unreadable_as_dir {
            std::fs::create_dir_all(&record).unwrap();
        } else {
            std::fs::create_dir_all(record.parent().unwrap()).unwrap();
            std::fs::write(&record, "{ not json").unwrap();
        }
        let report = validate_workspace(&fw);
        assert!(!report.is_complete(), "dir={unreadable_as_dir}");
        let shown = record.display().to_string();
        assert!(
            report.gaps.iter().any(|g| g.describe().contains(&shown)),
            "dir={unreadable_as_dir}: a gap must name {shown}: {:?}",
            report.gaps
        );
    }
}

// ---------------------------------------------------------------------------
// #12488 — a fresh HOME has no launch record yet.
// ---------------------------------------------------------------------------

/// A launch record for `fw`'s project that carries no `outputStyle` (#12488).
fn seed_record_without_style(fw: &FrameworkPaths) {
    crate::core::session_launch::set_launch_key(
        &fw.claude_home_dir(),
        "autoMemoryEnabled",
        serde_json::json!(false),
    )
    .unwrap();
}

/// Why: #12488 — after a fresh `tctl install`, `tm doctor` and `tm validate`
/// failed on `no outputStyle` although no session had launched to set one.
/// What: a provisioned workspace with no style in its settings file and no
/// launch record is complete.
/// Test: This is the test.
#[test]
fn a_fresh_home_with_no_launch_record_is_not_a_gap_12488() {
    let tmp = TempDir::new().unwrap();
    let fw = fully_provisioned(tmp.path());
    write_settings(&fw, "{}");
    let record = crate::core::session_launch::launch_keys_record_path(&fw.claude_home_dir());
    assert!(!record.exists(), "the fixture has no launch record");
    let report = validate_workspace(&fw);
    assert!(report.is_complete(), "{:?}", report.gaps);
    assert_eq!(report.notes, vec![OUTPUT_STYLE_AT_FIRST_LAUNCH.to_owned()]);
}

/// Why: #12488 Fail-Open Check — only the no-launch-record state is downgraded.
/// What: a launch record that exists and carries no `outputStyle` is still the
/// key gap, and nothing else.
/// Test: This is the test.
#[test]
fn a_launch_record_without_an_output_style_is_still_a_gap_12488() {
    let tmp = TempDir::new().unwrap();
    let fw = fully_provisioned(tmp.path());
    write_settings(&fw, "{}");
    seed_record_without_style(&fw);
    let report = validate_workspace(&fw);
    assert_eq!(report.gaps, vec![DeploymentGap::OutputStyleKeyMissing]);
    assert!(report.notes.is_empty(), "{:?}", report.notes);
}

/// Why: #12488 — the never-launched note holds only if the first launch writes
/// the launch-settings record and the output style; otherwise the note would
/// hide a workspace that stays without a style after it launches.
/// What: a managed workspace with no record (the note state), prepared by
/// [`crate::core::session_launch::prepare_session_for_managed_from`] — the
/// prep the managed spawn runs (`prepare_inproject_session`) — then holds a
/// record carrying `outputStyle`, and validates with no gap and no note.
/// Test: This is the test.
#[test]
#[serial_test::serial]
fn the_first_launch_writes_the_record_and_its_output_style_12488() {
    // #12488: the prep names credential-shaped launch keys, so the #9123 scan
    // counts this a credential test; the sandbox isolates the environment.
    let _sandbox = trusty_common::credentials::test_sandbox::CredentialSandbox::enter();
    // #3965: `#[serial]` + `$HOME` override — see `HomeGuard` above.
    let fake_home = TempDir::new().unwrap();
    let _home_guard = {
        let prior = std::env::var("HOME").ok();
        // SAFETY: serialized via `#[serial_test::serial]`.
        unsafe { std::env::set_var("HOME", fake_home.path()) };
        HomeGuard(prior)
    };
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let mut fw = FrameworkPaths::for_managed_project(tmp.path(), &workspace);
    fw.trusty_mpm_root = None;
    seed_agent_source(&fw, &["engineer"]);
    seed_skill_source(&fw, &["tm-doctor"]);
    let record = crate::core::session_launch::launch_keys_record_path(&workspace);
    assert!(!record.exists(), "the fixture has no launch record");
    assert_eq!(
        validate_workspace(&fw).notes,
        vec![OUTPUT_STYLE_AT_FIRST_LAUNCH.to_owned()],
        "before the first launch the workspace is in the note state"
    );

    crate::core::session_launch::prepare_session_for_managed_from(
        &fw,
        &workspace,
        &workspace,
        None,
        "first-launch-12488",
        Some(fake_home.path()),
        None,
    )
    .expect("the first launch prepares");

    let keys = crate::core::session_launch::read_launch_keys(&workspace)
        .expect("the record reads")
        .expect("the first launch writes the record");
    assert!(
        keys.get(crate::core::session_launch::launch_keys::OUTPUT_STYLE_KEY)
            .and_then(serde_json::Value::as_str)
            .is_some(),
        "the record carries outputStyle: {keys:?}"
    );
    let after = validate_workspace(&fw);
    assert!(after.gaps.is_empty(), "{:?}", after.gaps);
    assert!(after.notes.is_empty(), "{:?}", after.notes);
}
