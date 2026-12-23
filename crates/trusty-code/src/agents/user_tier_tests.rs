//! Tests for the user-level agent tier (#12707). Tempdir home only.

use super::*;
use crate::agents::{
    ResolveAgentError, available_agent_names_with_user_tier, resolve_agent,
    resolve_agent_with_user_tier,
};
use crate::paths::mpm::MpmPaths;

fn write_agent(dir: &Path, name: &str, desc: &str) {
    std::fs::create_dir_all(dir).expect("mkdir");
    std::fs::write(
        dir.join(format!("{name}.md")),
        format!("---\nname: {name}\ndescription: {desc}\n---\n\nBody.\n"),
    )
    .expect("write");
}

/// A tempdir home's user-tier agent dirs: an explicit Claude user dir, then MPM config.
fn home_tiers(home: &Path) -> (PathBuf, PathBuf, Vec<PathBuf>) {
    // #12779: the Claude tier exists only when named explicitly.
    let claude = home.join(".claude").display().to_string();
    let env = |n: &str| (n == "CLAUDE_CONFIG_DIR").then(|| claude.clone());
    let paths = MpmPaths::resolve_with(env, home).expect("resolve");
    let dirs = paths.user_tier_dirs("agents");
    (dirs[0].clone(), dirs[1].clone(), dirs)
}

fn desc(cfg: &AgentConfig) -> &str {
    cfg.agent.description.as_deref().unwrap_or_default()
}

#[test]
fn user_agent_appears_when_project_and_bundled_miss() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let project = tmp.path().join("project/.claude/agents");
    let (claude, mpm, dirs) = home_tiers(tmp.path());
    write_agent(&claude, "claude-only", "FROM CLAUDE");
    write_agent(&mpm, "mpm-only", "FROM MPM");

    let cfg = resolve_agent_with_user_tier(&project, &dirs, "claude-only").expect("claude");
    assert_eq!(desc(&cfg), "FROM CLAUDE");
    let cfg = resolve_agent_with_user_tier(&project, &dirs, "mpm-only").expect("mpm");
    assert_eq!(desc(&cfg), "FROM MPM");

    let names = available_agent_names_with_user_tier(&project, &dirs);
    assert!(names.contains(&"claude-only".to_string()), "{names:?}");
    assert!(names.contains(&"mpm-only".to_string()), "{names:?}");
    // The process tier is not installed in lib tests: no user tier there.
    assert!(matches!(
        resolve_agent(&project, "mpm-only"),
        Err(ResolveAgentError::NotFound { .. })
    ));
}

#[test]
fn precedence_project_beats_user_beats_bundled() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let project = tmp.path().join("project/.claude/agents");
    let (claude, mpm, dirs) = home_tiers(tmp.path());

    // Bundled only.
    let bundled = resolve_agent_with_user_tier(&project, &dirs, "engineer").expect("bundled");
    assert_ne!(desc(&bundled), "MPM");

    write_agent(&mpm, "engineer", "MPM");
    let cfg = resolve_agent_with_user_tier(&project, &dirs, "engineer").expect("mpm");
    assert_eq!(desc(&cfg), "MPM", "user tier beats bundled");

    write_agent(&claude, "engineer", "CLAUDE");
    let cfg = resolve_agent_with_user_tier(&project, &dirs, "engineer").expect("claude");
    assert_eq!(desc(&cfg), "CLAUDE", "Claude user dir beats MPM config");

    write_agent(&project, "engineer", "PROJECT");
    let cfg = resolve_agent_with_user_tier(&project, &dirs, "engineer").expect("project");
    assert_eq!(desc(&cfg), "PROJECT", "project beats user tier");
}

#[test]
fn claude_user_dir_beats_mpm_config_dir() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (claude, mpm, dirs) = home_tiers(tmp.path());
    write_agent(&claude, "writer", "CLAUDE");
    write_agent(&mpm, "writer", "MPM");
    write_agent(&mpm, "ops", "MPM");

    let found = discover_user_agents(&dirs);
    let names: Vec<&str> = found.iter().map(|(n, _, _)| n.as_str()).collect();
    assert_eq!(names, ["ops", "writer"]);
    assert_eq!(desc(&found[1].2), "CLAUDE");
    assert_eq!(found[1].1, claude.join("writer.md"));
}

#[test]
fn malformed_user_agent_is_skipped_not_fatal() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let project = tmp.path().join("project/.claude/agents");
    let (claude, mpm, dirs) = home_tiers(tmp.path());
    let broken = "---\nname: rust-engineer\nextends: does-not-exist\n---\n\nBroken.\n";
    std::fs::create_dir_all(&claude).expect("mkdir");
    std::fs::write(claude.join("rust-engineer.md"), broken).expect("write");

    // Only the broken user file: falls through to the bundled roster.
    let cfg = resolve_agent_with_user_tier(&project, &dirs, "rust-engineer").expect("bundled");
    assert!(cfg.system_prompt.content.contains("# Rust Engineer"));
    assert!(
        discover_user_agents(&dirs).is_empty(),
        "a malformed file is not listed"
    );

    // A valid lower user tier wins over the broken higher one.
    write_agent(&mpm, "rust-engineer", "MPM");
    let cfg = resolve_agent_with_user_tier(&project, &dirs, "rust-engineer").expect("mpm");
    assert_eq!(desc(&cfg), "MPM");
}

#[test]
fn list_overlays_user_tier_between_embedded_and_disk() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let project = tmp.path().join("project/.claude/agents");
    let (claude, _mpm, dirs) = home_tiers(tmp.path());
    write_agent(&claude, "user-only", "USER");
    write_agent(&claude, "engineer", "USER");
    write_agent(&claude, "qa", "USER");
    write_agent(&project, "qa", "PROJECT");

    let state = crate::agents::protocol::AgentsCatalogState::new(project.clone(), true);
    let listed = crate::agents::protocol::list_agents(&state, &dirs);
    let agents = listed["agents"].as_array().expect("agents");
    let tier_of = |name: &str| {
        let hits: Vec<_> = agents.iter().filter(|a| a["name"] == name).collect();
        assert_eq!(hits.len(), 1, "{name} listed once: {agents:?}");
        hits[0]["tier"].as_str().expect("tier").to_string()
    };
    assert_eq!(tier_of("user-only"), "user");
    assert_eq!(tier_of("engineer"), "user");
    assert_eq!(tier_of("qa"), "project");
    assert_eq!(tier_of("rust-engineer"), "embedded");
}

/// A trusty-mpm-deployed roster card in the user tier (#12707 review).
fn write_framework_copy(dir: &Path, name: &str) {
    std::fs::create_dir_all(dir).expect("mkdir");
    std::fs::write(
        dir.join(format!("{name}.md")),
        format!(
            "---\nname: {name}\nprovenance: framework-owned\nmodel: sonnet\n\
             tools: [Read, Bash]\n---\n\nDeployed copy.\n"
        ),
    )
    .expect("write");
}

fn allowed(cfg: &AgentConfig) -> Option<Vec<String>> {
    cfg.tools.as_ref().and_then(|t| t.allowed.clone())
}

#[test]
fn framework_roster_copy_keeps_the_ergo_override_and_floor() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let project = tmp.path().join("project/.claude/agents");
    let (_claude, mpm, dirs) = home_tiers(tmp.path());
    write_framework_copy(&mpm, "engineer");

    let cfg = resolve_agent_with_user_tier(&project, &dirs, "engineer").expect("engineer");
    assert_eq!(
        cfg.agent.model.as_deref(),
        Some("bedrock/us.amazon.ergo-1.0")
    );
    let grant = allowed(&cfg).expect("engineer has an allowlist");
    assert!(grant.iter().any(|t| t == "use_skill"), "{grant:?}");
}

#[test]
fn framework_research_copy_keeps_the_unrestricted_grant() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let project = tmp.path().join("project/.claude/agents");
    let (claude, _mpm, dirs) = home_tiers(tmp.path());
    let bundled = resolve_agent_with_user_tier(&project, &[], "research").expect("bundled");
    write_framework_copy(&claude, "research");

    let cfg = resolve_agent_with_user_tier(&project, &dirs, "research").expect("research");
    assert_eq!(allowed(&cfg), allowed(&bundled));
    assert_eq!(cfg.agent.model, bundled.agent.model);
}

#[test]
fn user_authored_roster_name_still_overrides() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let project = tmp.path().join("project/.claude/agents");
    let (claude, _mpm, dirs) = home_tiers(tmp.path());
    std::fs::create_dir_all(&claude).expect("mkdir");
    std::fs::write(
        claude.join("engineer.md"),
        "---\nname: engineer\nprovenance: user-authored\ndescription: MINE\n---\n\nMine.\n",
    )
    .expect("write");

    let cfg = resolve_agent_with_user_tier(&project, &dirs, "engineer").expect("engineer");
    assert_eq!(desc(&cfg), "MINE");
}

#[test]
fn base_templates_are_not_listed_from_the_user_tier() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (_claude, mpm, dirs) = home_tiers(tmp.path());
    write_agent(&mpm, "BASE-AGENT", "template");
    write_agent(&mpm, "ops-helper", "real");

    let names: Vec<String> = discover_user_agents(&dirs)
        .into_iter()
        .map(|(n, _, _)| n)
        .collect();
    assert_eq!(names, ["ops-helper"]);
}

/// #12707: on case-insensitive APFS `Engineer` opens the deployed
/// `engineer.md`; the classifier must still see a roster copy, so the bundled
/// Ergo engineer answers.
#[test]
fn mixed_case_roster_name_keeps_the_ergo_override() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let project = tmp.path().join("project/.claude/agents");
    let (_claude, mpm, dirs) = home_tiers(tmp.path());
    write_framework_copy(&mpm, "engineer");

    assert!(is_framework_roster_copy(
        &mpm.join("engineer.md"),
        "Engineer"
    ));
    let cfg = resolve_agent_with_user_tier(&project, &dirs, "Engineer").expect("Engineer");
    assert_eq!(
        cfg.agent.model.as_deref(),
        Some("bedrock/us.amazon.ergo-1.0")
    );
    let grant = allowed(&cfg).expect("engineer has an allowlist");
    assert!(grant.iter().any(|t| t == "use_skill"), "{grant:?}");
}
