//! Tests for the user-level skill tier (#12707). Tempdir home only.

use super::*;
use crate::paths::mpm::MpmPaths;

fn write_skill(dir: &Path, name: &str, desc: &str, body: &str) {
    let skill = dir.join(name);
    std::fs::create_dir_all(&skill).expect("mkdir");
    std::fs::write(
        skill.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {desc}\n---\n{body}\n"),
    )
    .expect("write");
}

fn home_tiers(home: &Path) -> (PathBuf, PathBuf, Vec<PathBuf>) {
    // #12779: the Claude tier exists only when named explicitly.
    let claude = home.join(".claude").display().to_string();
    let env = |n: &str| (n == "CLAUDE_CONFIG_DIR").then(|| claude.clone());
    let paths = MpmPaths::resolve_with(env, home).expect("resolve");
    let dirs = paths.user_tier_dirs("skills");
    (dirs[0].clone(), dirs[1].clone(), dirs)
}

fn desc_of<'a>(skills: &'a [SkillMetadata], name: &str) -> Option<&'a str> {
    skills
        .iter()
        .find(|m| m.name == name)
        .map(|m| m.description.as_str())
}

#[test]
fn user_skill_appears_and_precedence_holds() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let project = tmp.path().join("project/.claude/skills");
    let (claude, mpm, dirs) = home_tiers(tmp.path());
    write_skill(&mpm, "mpm-only", "MPM", "MPM BODY");
    write_skill(&mpm, "shared", "MPM", "MPM SHARED");
    write_skill(&claude, "shared", "CLAUDE", "CLAUDE SHARED");
    write_skill(&claude, "both", "CLAUDE", "CLAUDE BOTH");
    write_skill(&project, "both", "PROJECT", "PROJECT BOTH");
    // A user dir without a SKILL.md is skipped, not fatal.
    std::fs::create_dir_all(claude.join("empty-dir")).expect("mkdir");

    let known = discover_skill_metadata_with_user_tier(&project, &dirs);
    assert_eq!(desc_of(&known, "mpm-only"), Some("MPM"));
    assert_eq!(desc_of(&known, "shared"), Some("CLAUDE"));
    assert_eq!(desc_of(&known, "both"), Some("PROJECT"));
    assert_eq!(known.iter().filter(|m| m.name == "shared").count(), 1);
    assert!(desc_of(&known, "empty-dir").is_none());

    let body = |name| load_skill_body_with_user_tier(&project, &dirs, name, &known).expect(name);
    assert_eq!(body("mpm-only"), "MPM BODY");
    assert_eq!(body("shared"), "CLAUDE SHARED");
    assert_eq!(body("both"), "PROJECT BOTH");

    // The process tier is not installed in lib tests.
    assert!(desc_of(&discover_skill_metadata(&project), "mpm-only").is_none());
}

#[test]
fn user_skill_beats_a_bundled_default_of_the_same_name() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let project = tmp.path().join("project/.claude/skills");
    let (claude, _mpm, dirs) = home_tiers(tmp.path());
    let Some(default) = embedded_skill_metadata().into_iter().next() else {
        panic!("the default skill catalog is empty");
    };
    write_skill(&claude, &default.name, "USER OVERRIDE", "USER BODY");

    let known = discover_skill_metadata_with_user_tier(&project, &dirs);
    assert_eq!(desc_of(&known, &default.name), Some("USER OVERRIDE"));
    let body = load_skill_body_with_user_tier(&project, &dirs, &default.name, &known);
    assert_eq!(body.expect("body"), "USER BODY");
}

#[test]
fn list_labels_user_tier_skills() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let project_root = tmp.path().join("project");
    let (claude, mpm, dirs) = home_tiers(tmp.path());
    write_skill(&mpm, "mpm-only", "MPM", "x");
    write_skill(&claude, "both", "CLAUDE", "x");
    write_skill(&project_root.join(".claude/skills"), "both", "PROJECT", "x");

    let state = protocol::SkillsCatalogState::new(Some(&project_root));
    let listed =
        protocol::list_catalog(&state, try_embedded_skill_metadata(), &dirs).expect("catalog");
    let skills = listed["skills"].as_array().expect("skills");
    let tier_of = |name: &str| {
        skills
            .iter()
            .find(|s| s["name"] == name)
            .and_then(|s| s["tier"].as_str())
            .map(str::to_string)
    };
    assert_eq!(tier_of("mpm-only").as_deref(), Some("user"));
    assert_eq!(tier_of("both").as_deref(), Some("project"));
}
