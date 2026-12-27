//! `ta settings skills get`: the skills inside an instance's project tree
//! (#14063).
//!
//! Why: the owner keeps project skills as content within the project tree;
//! the native app lists them. No reader existed.
//! What: [`view`] scans the project directory with [`scan`]:
//! `.claude/skills/<dir>/SKILL.md` (source `claude`) and
//! `skills/<dir>/SKILL.md` (source `project`). Name and description come from
//! the file's frontmatter; the name defaults to the directory name. A skill
//! file that resolves outside the project tree is not listed.
//! Test: `super::tests::skills_tests`.

use std::path::Path;

use serde_json::{Value, json};

use super::SettingsError;
use crate::assistants::AssistantHome;
use crate::skills::manifest::authored::{frontmatter, value};

/// Where project skills live under the project directory, and their source.
pub const SKILL_ROOTS: [(&str, &str); 2] = [(".claude/skills", "claude"), ("skills", "project")];

/// `{instance, project_dir, skills: [{name, description, source, path}]}`.
///
/// What: no `project_dir` is an empty `skills` list with a null
/// `project_dir`: there is no project tree to read.
///
/// # Errors
///
/// [`SettingsError::Invalid`] for a declared directory that is gone or not
/// usable; [`SettingsError::Failed`] as [`scan`].
pub fn view(home: &AssistantHome) -> Result<Value, SettingsError> {
    let instance = home.id().as_str();
    let Some(dir) = super::project::usable_dir(home)? else {
        return Ok(json!({ "instance": instance, "project_dir": null, "skills": [] }));
    };
    Ok(json!({
        "instance": instance,
        "project_dir": dir.to_string_lossy(),
        "skills": scan(&dir)?,
    }))
}

/// Every skill under the canonical project directory `dir`, by path.
///
/// What: a skill root that does not exist holds none; a subdirectory with no
/// `SKILL.md` is not a skill. `path` is relative to `dir`.
///
/// # Errors
///
/// [`SettingsError::Failed`] when a skill root or a `SKILL.md` cannot be
/// read, never an empty or shortened list.
/// Test: `super::tests::skills_tests::both_roots_are_listed_with_frontmatter`,
/// `super::tests::skills_tests::a_skill_outside_the_project_is_not_listed`,
/// `super::tests::skills_tests::an_unreadable_skill_root_is_a_failure`.
pub fn scan(dir: &Path) -> Result<Vec<Value>, SettingsError> {
    let failed = |path: &Path, e: std::io::Error| {
        SettingsError::Failed(format!("`{}` could not be read ({e})", path.display()))
    };
    let mut skills = Vec::new();
    for (sub, source) in SKILL_ROOTS {
        let root = dir.join(sub);
        let entries = match std::fs::read_dir(&root) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(failed(&root, e)),
        };
        for entry in entries {
            let entry = entry.map_err(|e| failed(&root, e))?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            // A file beside the skill folders (a README) is not a skill.
            if !entry.path().is_dir() {
                continue;
            }
            let file = entry.path().join("SKILL.md");
            let real = match file.canonicalize() {
                Ok(real) => real,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(failed(&file, e)),
            };
            // #14063: a symlink out of the project tree lists nothing.
            if !real.starts_with(dir) {
                tracing::warn!(skill = %file.display(), "settings: a skill outside the project is not listed");
                continue;
            }
            let text = std::fs::read_to_string(&real).map_err(|e| failed(&file, e))?;
            let fm = frontmatter(&text);
            skills.push(json!({
                "name": fm.and_then(|f| value(f, "name")).unwrap_or_else(|| name.clone()),
                "description": fm.and_then(|f| value(f, "description")),
                "source": source,
                "path": format!("{sub}/{name}/SKILL.md"),
            }));
        }
    }
    skills.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
    Ok(skills)
}
