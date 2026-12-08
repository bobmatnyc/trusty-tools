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
//! has a bad config, a skill directory or file that is a symlink, and a skill
//! file that is not a regular file or is over its size cap, disables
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

use crate::agents::persona::strip_frontmatter;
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
/// The largest manifest a skill may carry, in bytes; a real one is under 2 KiB.
pub const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
/// The read-failure reason for a skill file that is not a regular file.
const NOT_REGULAR_FILE: &str = "it is not a regular file";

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

/// Load one skill directory, or the reason it is disabled. A leading `---`
/// frontmatter block in the instructions is stripped before the empty check.
/// Test: `tests::instructions_frontmatter_never_reaches_the_prompt`.
fn load_one(dir: &Path, dir_name: &str) -> Result<Skill, SkillError> {
    let too_large = SkillError::Read {
        file: MANIFEST_FILE.to_string(),
        reason: format!("it exceeds {MAX_MANIFEST_BYTES} bytes"),
    };
    let text = read(dir, MANIFEST_FILE, MAX_MANIFEST_BYTES, too_large)?;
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
    let raw = read(
        dir,
        INSTRUCTIONS_FILE,
        MAX_INSTRUCTIONS_BYTES,
        SkillError::InstructionsTooLarge,
    )?;
    // #12981: the shipped file carries content-manifest frontmatter; the
    // prompt gets only the body.
    let instructions = strip_frontmatter(&raw).to_string();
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

/// `dir/file` as UTF-8 text of at most `max_bytes`; a larger file is
/// `too_large`.
///
/// Why: a symlinked manifest or instructions file would put any file the
/// daemon can read into the manifest parser or the system prompt; a FIFO
/// would block the open, and so every ask; a file that grows while it is read
/// would pass a size check made before the read.
/// What: `lstat` refuses a symlink as [`SkillError::SymlinkFile`] and fails
/// closed on a metadata error; on Unix the open uses `O_NOFOLLOW`, so a
/// symlink swapped in after the check fails the open, and `O_NONBLOCK`, so a
/// FIFO does not wait for a writer. The open handle must be a regular file,
/// else [`SkillError::Read`]. The read stops at `max_bytes + 1`, so no more
/// than `max_bytes` is ever returned; non-UTF-8 text is [`SkillError::Read`].
/// Test: `tests::a_symlinked_manifest_disables_only_that_skill`,
/// `tests::a_symlinked_instructions_file_disables_only_that_skill`,
/// `tests::a_fifo_skill_file_disables_only_that_skill`.
fn read(
    dir: &Path,
    file: &str,
    max_bytes: u64,
    too_large: SkillError,
) -> Result<String, SkillError> {
    let path = dir.join(file);
    let refused = |reason: &str| SkillError::Read {
        file: file.to_string(),
        reason: reason.to_string(),
    };
    let read_error = |e: std::io::Error| refused(&e.to_string());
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
        // #12981: a FIFO must not block the open; its type is judged below.
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let handle = options.open(path).map_err(read_error)?;
    // #12981: judge the type and size on the open handle, then read bounded.
    let meta = handle.metadata().map_err(read_error)?;
    if !meta.is_file() {
        return Err(refused(NOT_REGULAR_FILE));
    }
    if meta.len() > max_bytes {
        return Err(too_large);
    }
    let mut bytes = Vec::new();
    handle
        .take(max_bytes + 1)
        .read_to_end(&mut bytes)
        .map_err(read_error)?;
    if bytes.len() as u64 > max_bytes {
        return Err(too_large);
    }
    String::from_utf8(bytes).map_err(|_| refused("it is not valid UTF-8"))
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
