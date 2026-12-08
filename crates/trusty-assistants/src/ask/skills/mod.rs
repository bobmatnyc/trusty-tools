//! Assistant-owned skills: one directory per skill under the instance home
//! (#12981, prototype under #12453).
//!
//! Why: a capability such as Izzie's Metro-North lookup belongs to one
//! assistant, not to every assistant on the host. Its instructions, its code
//! binding and its config live together in `<home>/skills/<name>/`, so an
//! assistant whose home has no such directory gets no tool and no prompt text.
//! What: [`Skills::load`] reads every `<home>/skills/<name>/` holding
//! [`MANIFEST_FILE`] (TOML: `name`, `description`, `native_tools`, `[config]`)
//! and [`INSTRUCTIONS_FILE`]. Fail closed: a manifest that does not parse,
//! carries an unknown key, names a tool outside [`catalog::NATIVE_TOOLS`], or
//! has a bad config, and a skill directory or file that is a symlink, disables
//! that whole skill (no tool, no instructions) and is logged; the other
//! skills and the rest of the assistant are unaffected.
//! [`register_skills`] adds the loaded skills' tools to the ask registry and
//! [`skills_prompt`] gives their instructions for the system prompt.
//! Test: `tests` — the whole module.

use std::fs::OpenOptions;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use serde::Deserialize;
use trusty_code::tools::{ToolExecutor, ToolRegistry};

use crate::assistants::AssistantHome;

pub mod catalog;

/// The skills directory under an instance home.
pub const SKILLS_DIR: &str = "skills";
/// A skill's manifest, inside its directory.
pub const MANIFEST_FILE: &str = "skill.toml";
/// A skill's instructions, inside its directory.
pub const INSTRUCTIONS_FILE: &str = "instructions.md";
/// The largest instructions file a skill may carry, in bytes.
pub const MAX_INSTRUCTIONS_BYTES: u64 = 64 * 1024;

/// A skill manifest. Unknown keys are refused.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    name: String,
    description: String,
    #[serde(default)]
    native_tools: Vec<String>,
    #[serde(default)]
    config: toml::Table,
}

/// Why one skill was disabled. Every variant disables the whole skill.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SkillError {
    #[error("cannot read {file}: {reason}")]
    Read { file: String, reason: String },
    #[error("malformed manifest: {0}")]
    Manifest(String),
    #[error("the manifest names `{name}` but the directory is `{dir}`")]
    NameMismatch { name: String, dir: String },
    #[error("`{0}` is not a native tool in the catalog")]
    UnknownTool(String),
    #[error("native tool `{0}` is named twice")]
    DuplicateTool(String),
    #[error("bad config: {0}")]
    Config(String),
    #[error("the instructions are empty")]
    EmptyInstructions,
    #[error("the instructions exceed 64 KiB")]
    InstructionsTooLarge,
    #[error("a skill directory may not be a symlink")]
    Symlink,
    #[error("`{0}` may not be a symlink")]
    SymlinkFile(String),
}

/// One loaded skill.
pub struct Skill {
    pub name: String,
    pub description: String,
    pub instructions: String,
    pub tools: Vec<Arc<dyn ToolExecutor>>,
}

/// The skills of one home: those loaded and those disabled, by directory name.
#[derive(Default)]
pub struct Skills {
    pub loaded: Vec<Skill>,
    pub disabled: Vec<(String, SkillError)>,
}

impl Skills {
    /// The skills under `<home>/skills/`; none when the directory is absent.
    /// Test: `tests::a_home_without_skills_gets_no_train_tool`.
    pub fn load(home: &AssistantHome) -> Self {
        Self::load_dir(&home.path().join(SKILLS_DIR))
    }

    /// The skills under `dir`, in directory-name order.
    ///
    /// What: a stray file is ignored; a symlinked directory, or a skill naming
    /// a tool an earlier skill already bound, is disabled.
    /// Test: `tests::a_malformed_manifest_disables_only_that_skill`.
    pub fn load_dir(dir: &Path) -> Self {
        let mut skills = Self::default();
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return skills,
            Err(e) => {
                tracing::warn!(
                    dir = %dir.display(),
                    "skills: cannot list the skills directory: {e}"
                );
                return skills;
            }
        };
        let mut dirs: Vec<(String, bool)> = entries
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let kind = entry.file_type().ok()?;
                let name = entry.file_name().into_string().ok()?;
                (kind.is_dir() || kind.is_symlink()).then_some((name, kind.is_symlink()))
            })
            .collect();
        dirs.sort();
        for (name, symlink) in dirs {
            let result = if symlink {
                Err(SkillError::Symlink)
            } else {
                load_one(&dir.join(&name), &name)
            };
            let result = result.and_then(|skill| skills.unclaimed(skill));
            match result {
                Ok(skill) => skills.loaded.push(skill),
                Err(error) => {
                    tracing::warn!(skill = %name, "skills: skill disabled: {error}");
                    skills.disabled.push((name, error));
                }
            }
        }
        skills
    }

    /// `skill`, unless a loaded skill already binds one of its tools.
    fn unclaimed(&self, skill: Skill) -> Result<Skill, SkillError> {
        for tool in &skill.tools {
            let taken = self
                .loaded
                .iter()
                .flat_map(|s| &s.tools)
                .any(|t| t.name() == tool.name());
            if taken {
                return Err(SkillError::DuplicateTool(tool.name().to_string()));
            }
        }
        Ok(skill)
    }

    /// The system-prompt block for the loaded skills; empty when none loaded.
    /// Test: `tests::a_home_with_the_skill_gets_the_train_tools`.
    pub fn prompt_block(&self) -> String {
        let mut block = String::new();
        for skill in &self.loaded {
            block.push_str(&format!(
                "\n---\nSkill `{}` (from this assistant's own skills directory):\n{}\n",
                skill.name,
                skill.instructions.trim_end()
            ));
        }
        block
    }
}

/// Load one skill directory, or the reason it is disabled.
fn load_one(dir: &Path, dir_name: &str) -> Result<Skill, SkillError> {
    let text = read(dir, MANIFEST_FILE, None)?;
    let manifest: Manifest =
        toml::from_str(&text).map_err(|e| SkillError::Manifest(e.message().to_string()))?;
    if manifest.name != dir_name {
        return Err(SkillError::NameMismatch {
            name: manifest.name,
            dir: dir_name.to_string(),
        });
    }
    for (i, tool) in manifest.native_tools.iter().enumerate() {
        if manifest.native_tools[..i].contains(tool) {
            return Err(SkillError::DuplicateTool(tool.clone()));
        }
    }
    let tools = catalog::build(&manifest.native_tools, &manifest.config)?;
    let instructions = read(dir, INSTRUCTIONS_FILE, Some(MAX_INSTRUCTIONS_BYTES))?;
    if instructions.trim().is_empty() {
        return Err(SkillError::EmptyInstructions);
    }
    Ok(Skill {
        name: manifest.name,
        description: manifest.description,
        instructions,
        tools,
    })
}

/// `dir/file` as text; with `max_bytes`, a larger file is
/// [`SkillError::InstructionsTooLarge`].
///
/// Why: a symlinked manifest or instructions file would put any file the
/// daemon can read into the manifest parser or the system prompt.
/// What: `lstat` refuses a symlink as [`SkillError::SymlinkFile`] and fails
/// closed on a metadata error; on Unix the open uses `O_NOFOLLOW`, so a
/// symlink swapped in after the check fails the open. The size comes from the
/// open handle.
/// Test: `tests::a_symlinked_manifest_disables_only_that_skill`,
/// `tests::a_symlinked_instructions_file_disables_only_that_skill`.
fn read(dir: &Path, file: &str, max_bytes: Option<u64>) -> Result<String, SkillError> {
    let path = dir.join(file);
    let read_error = |e: std::io::Error| SkillError::Read {
        file: file.to_string(),
        reason: e.to_string(),
    };
    // #12981: refuse a symlinked file the way a symlinked skill directory is.
    let checked = std::fs::symlink_metadata(&path).map_err(read_error)?;
    if checked.is_symlink() {
        return Err(SkillError::SymlinkFile(file.to_string()));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let mut handle = options.open(&path).map_err(read_error)?;
    let size = handle.metadata().map_err(read_error)?.len();
    if max_bytes.is_some_and(|max| size > max) {
        return Err(SkillError::InstructionsTooLarge);
    }
    let mut text = String::new();
    handle.read_to_string(&mut text).map_err(read_error)?;
    Ok(text)
}

/// Register the tools of every skill loaded from `home` into `registry`.
///
/// What: a skill whose tool name is already registered is skipped whole and
/// logged; nothing already in `registry` is replaced.
/// Test: `tests::a_home_with_the_skill_gets_the_train_tools`,
/// `tests::a_home_without_skills_gets_no_train_tool`.
pub fn register_skills(registry: &mut ToolRegistry, home: &AssistantHome) {
    for skill in Skills::load(home).loaded {
        if let Some(taken) = skill.tools.iter().find(|t| registry.contains(t.name())) {
            tracing::warn!(
                skill = %skill.name,
                tool = taken.name(),
                "skills: tool already registered; skill skipped"
            );
            continue;
        }
        for tool in skill.tools {
            registry.register(tool);
        }
    }
}

/// The system-prompt text of the skills loaded from `home`; empty when none.
/// Test: `tests::a_home_without_skills_gets_no_train_tool`.
pub fn skills_prompt(home: &AssistantHome) -> String {
    Skills::load(home).prompt_block()
}

#[cfg(test)]
mod tests;
