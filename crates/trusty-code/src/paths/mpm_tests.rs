//! Tests for `paths::mpm` (#12707): MPM paths come from the install source,
//! and tcode's reads never write under an MPM path.
//!
//! Every test uses a tempdir home and an injected env; none reads the real `~`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::*;

fn no_env(_: &str) -> Option<String> {
    None
}

/// An env lookup that sets only `CLAUDE_CONFIG_DIR` to `dir`.
fn claude_env(dir: &Path) -> impl Fn(&str) -> Option<String> {
    let value = dir.display().to_string();
    move |n: &str| (n == "CLAUDE_CONFIG_DIR").then(|| value.clone())
}

/// An MPM-shaped home: Claude user agents/skills (an explicit
/// `CLAUDE_CONFIG_DIR`), trusty-mpm's managed config folder, trusty-mpm's home
/// with its config, and a project with `.claude` and `.trusty-mpm.toml`.
pub(crate) fn mpm_home_fixture() -> (tempfile::TempDir, MpmPaths) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path();
    let paths = MpmPaths::resolve_with(claude_env(&home.join(".claude")), home).expect("resolve");
    let claude = paths.claude_user_dir.clone().expect("explicit Claude dir");
    let write = |path: PathBuf, body: &str| {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, body).expect("write");
    };
    let agent = |desc: &str| format!("---\nname: engineer\ndescription: {desc}\n---\n\nBody.\n");
    write(claude.join("agents/engineer.md"), &agent("USER"));
    write(
        paths.mpm_config_dir.join("agents/engineer.md"),
        &agent("MPM"),
    );
    write(
        paths.mpm_config_dir.join("skills/mpm-skill/SKILL.md"),
        "---\nname: mpm-skill\ndescription: from mpm\n---\nMPM BODY\n",
    );
    write(
        claude.join("skills/user-skill/SKILL.md"),
        "---\nname: user-skill\ndescription: from claude\n---\nUSER BODY\n",
    );
    write(
        paths.mpm_home.join("config.toml"),
        "[agents]\nsources = [\"user\"]\n",
    );
    write(home.join("project/.trusty-mpm.toml"), "worktree = false\n");
    write(home.join("project/.claude/agents/pm.md"), &agent("PROJECT"));
    (tmp, paths)
}

#[test]
fn defaults_follow_home() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path();
    let paths = MpmPaths::resolve_with(no_env, home).expect("resolve");
    // #12779 (D3g): no implicit `<home>/.claude` tier.
    assert_eq!(paths.claude_user_dir, None);
    assert_eq!(
        paths.mpm_config_dir,
        home.join(".trusty-tools/trusty-mpm/claude-config") // path-literal: allow (fixture: the documented layout, named by hand)
    );
    assert_eq!(paths.mpm_home, home.join(".trusty-mpm")); // path-literal: allow (fixture: the documented layout, named by hand)
}

/// The install file `~/.trusty-tools/install.toml` is the source of truth.
#[test]
fn install_file_relocates_every_mpm_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let alt = tmp.path().join("alt");
    let cc = tmp.path().join("cc");
    let file = trusty_common::install_paths::install_file_path(&home);
    std::fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
    std::fs::write(
        &file,
        format!(
            "config_dir = \"{}\"\nclaude_config_dir = \"{}\"\n",
            alt.display(),
            cc.display()
        ),
    )
    .expect("write install.toml");

    let paths = MpmPaths::resolve_with(no_env, &home).expect("resolve");
    assert_eq!(paths.claude_user_dir.as_ref(), Some(&cc));
    assert_eq!(paths.user_tier_dirs("agents")[0], cc.join("agents"));
    assert_eq!(
        paths.mpm_config_dir,
        alt.join(".trusty-tools/trusty-mpm/claude-config")
    );
    assert_eq!(paths.mpm_home, alt.join(".trusty-mpm")); // path-literal: allow (fixture: the documented layout, named by hand)
}

#[test]
fn env_beats_install_file() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let file = trusty_common::install_paths::install_file_path(&home);
    std::fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
    std::fs::write(&file, "config_dir = \"/from/file\"\n").expect("write");
    let env_dir = tmp.path().join("env");
    let env_value = env_dir.display().to_string();
    let env = |n: &str| (n == "TRUSTY_MPM_CONFIG_DIR").then(|| env_value.clone());

    let paths = MpmPaths::resolve_with(env, &home).expect("resolve");
    assert_eq!(paths.mpm_home, env_dir.join(".trusty-mpm")); // path-literal: allow (fixture: the documented layout, named by hand)
}

#[test]
fn broken_install_file_is_an_error_not_a_guess() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let file = trusty_common::install_paths::install_file_path(tmp.path());
    std::fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
    std::fs::write(&file, "config_dir = \"relative\"\n").expect("write");
    assert!(MpmPaths::resolve_with(no_env, tmp.path()).is_err());
}

/// #12779 (D3g): with no `CLAUDE_CONFIG_DIR` and no install-file
/// `claude_config_dir`, the user tier is the MPM tier only.
#[test]
fn no_claude_dir_means_mpm_tier_only() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path();
    let paths = MpmPaths::resolve_with(no_env, home).expect("resolve");
    for rel in ["agents", "skills"] {
        assert_eq!(
            paths.user_tier_dirs(rel),
            vec![paths.mpm_config_dir.join(rel)],
            "{rel}"
        );
        assert!(
            !paths
                .user_tier_dirs(rel)
                .iter()
                .any(|d| d.starts_with(home.join(".claude"))),
            "{rel}: an implicit ~/.claude tier"
        );
    }
}

/// #12779: an explicit `CLAUDE_CONFIG_DIR` is the Claude tier, above MPM.
#[test]
fn claude_config_dir_env_is_the_claude_tier() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let cc = tmp.path().join("cc");
    let paths = MpmPaths::resolve_with(claude_env(&cc), &home).expect("resolve");
    assert_eq!(
        paths.user_tier_dirs("skills"),
        vec![cc.join("skills"), paths.mpm_config_dir.join("skills")]
    );
}

#[test]
fn user_tier_dirs_order_and_dedupe() {
    let paths = MpmPaths {
        claude_user_dir: Some(PathBuf::from("/h/.claude")),
        mpm_config_dir: PathBuf::from("/h/.trusty-tools/trusty-mpm/claude-config"),
        mpm_home: PathBuf::from("/h/.trusty-mpm"),
    };
    assert_eq!(
        paths.user_tier_dirs("agents"),
        vec![
            PathBuf::from("/h/.claude/agents"),
            PathBuf::from("/h/.trusty-tools/trusty-mpm/claude-config/agents"),
        ]
    );
    let inside_mpm_session = MpmPaths {
        claude_user_dir: Some(paths.mpm_config_dir.clone()),
        ..paths
    };
    assert_eq!(inside_mpm_session.user_tier_dirs("skills").len(), 1);
}

/// No lib test installs the process tier, so none reads the real `~`.
#[test]
fn uninstalled_process_tier_is_empty() {
    assert!(user_tier_dirs("agents").is_empty());
    assert!(user_tier_dirs("skills").is_empty());
}

/// Every file and directory under `root`, with its bytes and mtime.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, (Option<Vec<u8>>, SystemTime)> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("read_dir").flatten() {
            let path = entry.path();
            let meta = entry.metadata().expect("metadata");
            let mtime = meta.modified().expect("mtime");
            if meta.is_dir() {
                stack.push(path.clone());
                out.insert(path, (None, mtime));
            } else {
                out.insert(
                    path.clone(),
                    (Some(std::fs::read(&path).expect("read")), mtime),
                );
            }
        }
    }
    out
}

/// tcode's agent and skill reads leave every MPM path byte- and
/// mtime-identical, and create nothing new under the home.
#[test]
fn no_write_lands_in_an_mpm_path() {
    let (tmp, paths) = mpm_home_fixture();
    let home = tmp.path();
    let claude_dir = paths.claude_user_dir.clone().expect("explicit Claude dir");
    let project = home.join("project");
    let before = snapshot(home);

    let agent_dirs = paths.user_tier_dirs("agents");
    let skill_dirs = paths.user_tier_dirs("skills");
    let project_agents = crate::agents::locate_agents_dir(&project);
    let project_skills = crate::skills::locate_skills_dir(&project);

    for name in ["engineer", "pm", "rust-engineer", "no-such-agent"] {
        let _ = crate::agents::resolve_agent_with_user_tier(&project_agents, &agent_dirs, name);
    }
    let _ = crate::agents::available_agent_names_with_user_tier(&project_agents, &agent_dirs);
    let state = crate::agents::protocol::AgentsCatalogState::new(project_agents.clone(), true);
    let _ = crate::agents::protocol::list_agents(&state, &agent_dirs);
    let known = crate::skills::discover_skill_metadata_with_user_tier(&project_skills, &skill_dirs);
    for name in ["mpm-skill", "user-skill"] {
        let _ = crate::skills::load_skill_body_with_user_tier(
            &project_skills,
            &skill_dirs,
            name,
            &known,
        );
    }
    let skills_state = crate::skills::protocol::SkillsCatalogState::new(Some(&project));
    let _ = crate::skills::protocol::list_catalog(
        &skills_state,
        crate::skills::try_embedded_skill_metadata(),
        &skill_dirs,
    );

    let after = snapshot(home);
    assert_eq!(before, after, "a tcode read changed a file under the home");
    for mpm_path in [
        &claude_dir,
        &paths.mpm_config_dir,
        &paths.mpm_home,
        &project.join(".claude"),
    ] {
        assert!(before.keys().any(|p| p.starts_with(mpm_path)));
    }
}
