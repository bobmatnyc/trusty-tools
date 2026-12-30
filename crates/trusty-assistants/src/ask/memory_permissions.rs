//! The manifest's memory permissions on the ask path (#12453 G3).
//!
//! Why: the ask offered its memory tools by the turn's origin alone. The
//! agent manifest's `memory.read` and `memory.write` scopes, its
//! `[tools].allow` list and the knowledge mutation guard were checked only by
//! `BoundMemory::execute`, which no ask calls, so an assistant without
//! `memory.write` could still save on an owner turn.
//! What: [`MemoryGrants`] reads the instance's manifest with the checks
//! `BoundMemory` uses ([`scope_granted`], [`allow_patterns`],
//! [`allow_patterns_grant`]); a tool it refuses is not registered. Each call
//! passes [`checked_call`] first: a write takes the mutation guard, then the
//! grants are read again. A manifest that cannot be read grants nothing. These
//! checks only narrow what the origin rules
//! ([`super::super::memory_write::tools_for`]) allow. #12453 (Architect
//! ruling): the allow list gates the writes only, and the old `memory_write`
//! entry ([`LEGACY_WRITE`]) names both; until #14748, `memory_remember` names
//! `memory_forget` too. Every read, native `memory_list` and the trusty-memory
//! reads, now needs the `memory.read` scope, which is new on the ask path; the
//! allow list does not gate reads. The shipped `personal-assistant` manifest
//! grants no `memory.read`. A uniform allow list for reads is later work.
//! Test: `crate::ask::tests::memory_permissions_tests` — the whole module.

use std::fs::File;
use std::path::PathBuf;

use trusty_code::mcp::composed_name;

use super::super::memory_read::{MEMORY_READ_TOOLS, MEMORY_SERVER};
use super::super::memory_write::{MEMORY_FORGET_TOOL_NAME, MEMORY_REMEMBER_TOOL_NAME};
use crate::agents::AgentConfig;
use crate::assistants::AssistantHome;
use crate::tools::assistant_memory::{allow_patterns_grant, scope_granted};

/// The scope every memory read of the ask needs.
const READ_SCOPE: &str = "memory.read";
/// The scope a save or a forget needs.
const WRITE_SCOPE: &str = "memory.write";

/// The old allow entry for memory writes. #12453 (Architect ruling): it
/// still names `memory_remember` and `memory_forget` on the ask.
const LEGACY_WRITE: &str = "memory_write";

/// Whether `name` is one of the ask's memory writes: a save or a forget.
fn is_write(name: &str) -> bool {
    matches!(name, MEMORY_REMEMBER_TOOL_NAME | MEMORY_FORGET_TOOL_NAME)
}

/// Whether allow list `patterns` grant memory write `name`: a pattern names
/// it, or the [`LEGACY_WRITE`] entry; a `memory_remember` grant also grants
/// `memory_forget`, so the `replaces` correction too.
/// Test: `crate::ask::tests::memory_permissions_tests::the_shipped_assistant_and_izzie_manifests_keep_forget_and_the_correction`,
/// `crate::ask::tests::memory_permissions_tests::a_forced_call_to_a_refused_memory_tool_writes_nothing`.
fn allow_grants_write(name: &str, patterns: &[String]) -> bool {
    allow_patterns_grant(name, patterns)
        || allow_patterns_grant(LEGACY_WRITE, patterns)
        // #14748: temporary - memory_remember also grants forget until the manifest rollout
        || (name == MEMORY_FORGET_TOOL_NAME
            && allow_patterns_grant(MEMORY_REMEMBER_TOOL_NAME, patterns))
}

/// Whether `name` is a loaded trusty-memory read ([`MEMORY_READ_TOOLS`]).
/// Test: `crate::ask::tests::memory_read_tests::memory_reads_follow_the_read_scope_not_the_allow_list`.
pub(crate) fn is_mcp_read(name: &str) -> bool {
    MEMORY_READ_TOOLS
        .iter()
        .any(|tool| composed_name(MEMORY_SERVER, tool) == name)
}

/// What one manifest grants the ask's memory tools.
#[derive(Debug, Clone)]
struct Granted {
    /// `memory.read` is among the effective scopes.
    read: bool,
    /// `memory.write` is among the effective scopes.
    write: bool,
    /// `[tools].allow` with `[skills].allow` expanded; `None`: neither is set.
    patterns: Option<Vec<String>>,
}

/// The memory permissions of one assistant's manifest, read once.
#[derive(Debug, Clone)]
pub(crate) struct MemoryGrants {
    /// What the manifest grants, or why it could not be read.
    granted: Result<Granted, String>,
}

impl MemoryGrants {
    /// The grants of `home`'s instance, from the agent directories.
    pub(crate) fn for_home(home: &AssistantHome) -> Self {
        Self::in_dirs(&agent_dirs(home), home.id().as_str())
    }

    /// The grants of `assistant`'s manifest in `dirs`. An unreadable or
    /// invalid manifest grants nothing, and that is logged.
    /// Test: `crate::ask::tests::memory_permissions_tests::an_invalid_or_missing_manifest_gets_no_memory_tool`.
    pub(crate) fn in_dirs(dirs: &[PathBuf], assistant: &str) -> Self {
        let granted = AgentConfig::by_name_in(dirs, assistant)
            .map_err(|e| format!("the assistant manifest cannot be read ({e})"))
            .and_then(|config| {
                let patterns = allow_patterns(&config)
                    .map_err(|e| format!("the allow list cannot be resolved ({e})"))?;
                Ok(Granted {
                    read: scope_granted(&config, READ_SCOPE),
                    write: scope_granted(&config, WRITE_SCOPE),
                    patterns,
                })
            });
        if let Err(reason) = &granted {
            tracing::warn!(assistant = %assistant, reason = %reason, "ask: no memory tool is granted");
        }
        Self { granted }
    }

    /// Why the manifest refuses memory tool `name`, or `None` when it grants
    /// it. What: the tool's scope (`memory.write` for a save or a forget,
    /// else `memory.read`); for a write, when an allow list is set,
    /// [`allow_grants_write`]. A read needs its scope only. The reason names
    /// no memory text.
    /// Test: `crate::ask::tests::memory_permissions_tests::an_owner_turn_without_memory_write_gets_no_write_tool`,
    /// `crate::ask::tests::memory_permissions_tests::a_memory_tool_missing_from_tools_allow_is_not_offered`,
    /// `crate::ask::tests::memory_permissions_tests::the_old_memory_write_entry_keeps_remember_list_and_forget`,
    /// `crate::ask::tests::memory_read_tests::memory_reads_follow_the_read_scope_not_the_allow_list`.
    pub(crate) fn refusal(&self, name: &str) -> Option<String> {
        let granted = match &self.granted {
            Ok(granted) => granted,
            Err(reason) => return Some(format!("refused: {reason}")),
        };
        let (scope, held) = match is_write(name) {
            true => (WRITE_SCOPE, granted.write),
            false => (READ_SCOPE, granted.read),
        };
        if !held {
            return Some(format!(
                "refused: the assistant manifest does not grant {scope}"
            ));
        }
        // #12453: the allow list gates the writes only; a read has its scope.
        match &granted.patterns {
            Some(patterns) if is_write(name) && !allow_grants_write(name, patterns) => {
                Some(format!("refused: [tools].allow does not name {name}"))
            }
            _ => None,
        }
    }

    /// Whether memory tool `name` may be offered: [`Self::refusal`] is `None`.
    pub(crate) fn allows(&self, name: &str) -> bool {
        match self.refusal(name) {
            None => true,
            Some(reason) => {
                tracing::debug!(tool = %name, reason = %reason, "ask: memory tool not offered");
                false
            }
        }
    }
}

/// Refuse a call of memory tool `name` that `home`'s manifest does not grant
/// now; `replaces` says a save names drawers it corrects, which also needs
/// the forget grant (#13138).
///
/// What: a write first takes the knowledge mutation guard and returns it, so
/// the caller holds it to the end of the call, as `BoundMemory::execute` does;
/// the grants are read under it ([`grants_under_guard`]). A read takes no
/// guard. The `Err` names no memory text.
/// Test: `crate::ask::tests::memory_permissions_tests::a_refusing_mutation_guard_stops_the_write`,
/// `crate::ask::tests::memory_permissions_tests::a_forced_call_to_a_refused_memory_tool_writes_nothing`,
/// `crate::ask::tests::memory_permissions_tests::the_shipped_assistant_and_izzie_manifests_keep_forget_and_the_correction`.
pub(crate) async fn checked_call(
    home: &AssistantHome,
    name: &str,
    replaces: bool,
) -> Result<Option<File>, String> {
    let (guard, grants) = grants_under_guard(home, is_write(name)).await?;
    if let Some(refused) = grants.refusal(name) {
        return Err(refused);
    }
    // #14748: no refusal here while memory_remember grants forget.
    if replaces && let Some(refused) = grants.refusal(MEMORY_FORGET_TOOL_NAME) {
        return Err(format!("{refused}; a correction removes drawers"));
    }
    Ok(guard)
}

/// The mutation guard under which a memory change the owner said yes to is
/// carried out, or why it may not be (#12453).
///
/// Why: a held save or forget passed [`checked_call`] when it was asked, but
/// the grant can be revoked, or the manifest broken, before the yes; the
/// delete itself runs only after the yes.
/// What: takes the guard once, then needs the `memory_remember` grant when
/// `saves` and the `memory_forget` grant when `forgets`
/// ([`allow_grants_write`]). The caller holds the guard across every
/// save and delete; it takes no second guard, which would wait on this one.
/// Test: `crate::ask::tests::memory_permissions_tests::a_save_whose_grant_is_revoked_before_the_yes_stores_nothing`,
/// `crate::ask::tests::memory_permissions_tests::a_forget_whose_grant_is_revoked_before_the_yes_deletes_nothing`,
/// `crate::ask::tests::memory_permissions_tests::a_guard_refusing_at_the_yes_changes_nothing`.
pub(crate) async fn change_guard(
    home: &AssistantHome,
    saves: bool,
    forgets: bool,
) -> Result<File, String> {
    let (guard, grants) = grants_under_guard(home, true).await?;
    let needed = [
        (saves, MEMORY_REMEMBER_TOOL_NAME),
        (forgets, MEMORY_FORGET_TOOL_NAME),
    ];
    for (_, name) in needed.into_iter().filter(|(needed, _)| *needed) {
        if let Some(refused) = grants.refusal(name) {
            return Err(refused);
        }
    }
    guard.ok_or_else(|| "refused: the knowledge mutation guard was not taken".into())
}

/// `home`'s grants, read after the knowledge mutation guard is taken when
/// `write`, so Settings cannot revoke them while the guard is held; the guard
/// too. An unavailable manifest refuses a write.
async fn grants_under_guard(
    home: &AssistantHome,
    write: bool,
) -> Result<(Option<File>, MemoryGrants), String> {
    let dirs = agent_dirs(home);
    let assistant = home.id().as_str().to_string();
    let guard = if write {
        let Some((manifest, _)) =
            crate::operations::agent_paths::resolve_agent_paths(&dirs, &assistant)
        else {
            return Err("refused: the assistant manifest is unavailable".into());
        };
        let guard = crate::knowledge::execution::mutation_guard(&manifest)
            .await
            .map_err(|e| format!("refused: the knowledge mutation guard refused ({e})"))?;
        Some(guard)
    } else {
        None
    };
    // #7396: the manifest read and the skill walk stay off the runtime worker.
    let grants = tokio::task::spawn_blocking(move || MemoryGrants::in_dirs(&dirs, &assistant))
        .await
        .map_err(|e| format!("refused: the memory permissions could not be read ({e})"))?;
    Ok((guard, grants))
}

/// `config`'s `[tools].allow` with its `[skills].allow` expanded; `None` when
/// neither is set. Shared with `BoundMemory`'s `operation_granted`. Without
/// `[skills].allow` the skill catalog is not read; the ask calls this per ask.
/// Test: `crate::ask::tests::memory_permissions_tests::a_memory_tool_missing_from_tools_allow_is_not_offered`.
pub(crate) fn allow_patterns(config: &AgentConfig) -> std::io::Result<Option<Vec<String>>> {
    let root = std::env::current_dir()?;
    let Some(skills) = config.skills.allow.as_ref() else {
        return Ok(config.tools.allow.clone());
    };
    let catalog = crate::skills::manifest::SkillCatalog::builtin().with_authored(
        crate::skills::manifest::authored::load_from_paths(
            &crate::skills::sources::SkillSourceRegistry::load(&root).resolved_paths(),
        ),
    );
    let (patterns, _) = crate::skills::manifest::effective_tool_patterns(
        config.tools.allow.as_ref(),
        Some(skills),
        &catalog,
    );
    Ok(patterns)
}

/// The agent directories the manifest of `home` is read from.
#[cfg(not(test))]
fn agent_dirs(_home: &AssistantHome) -> Vec<PathBuf> {
    crate::agents::agents_dir_candidates()
}

/// The agent directories a test installed for `home`, else
/// [`test_seam::granting_dir`].
#[cfg(test)]
fn agent_dirs(home: &AssistantHome) -> Vec<PathBuf> {
    test_seam::dirs_for(home)
}

/// The per-home agent directories tests install (#12453 G3).
///
/// Why: a test home has no manifest in the production agent directories, and
/// a task-local does not reach the `spawn_blocking` of [`checked_call`].
/// What: [`install`] points one home's grants at its directories until the
/// guard drops. Any other home reads its own [`granting_dir`], whose real
/// manifest grants every memory tool, so a test about something else keeps
/// the tools it had. Compiled only under `cfg(test)`.
#[cfg(test)]
pub(crate) mod test_seam {
    use std::hash::{Hash, Hasher};
    use std::path::PathBuf;
    use std::sync::{Mutex, OnceLock};

    use crate::assistants::AssistantHome;

    /// The directories installed per home path.
    static INSTALLED: Mutex<Vec<(PathBuf, Vec<PathBuf>)>> = Mutex::new(Vec::new());

    /// A manifest granting both memory scopes, with no allow list.
    const GRANTING: &str = "[agent]\nname='{id}'\nrole='assistant'\nmodel='fixture'\n\
        description='Synthetic'\n[llm]\nmax_tokens=128\ntemperature=0.0\n[system_prompt]\n\
        content='Synthetic'\n[tools]\nscopes=['memory.read','memory.write']\n";

    /// Removes its home's directories when dropped.
    pub(crate) struct Installed(PathBuf);

    impl Drop for Installed {
        fn drop(&mut self) {
            if let Ok(mut all) = INSTALLED.lock() {
                all.retain(|(home, _)| home != &self.0);
            }
        }
    }

    /// Read `home`'s grants from `dirs` until the result drops.
    pub(crate) fn install(home: &AssistantHome, dirs: Vec<PathBuf>) -> Installed {
        let path = home.path().to_path_buf();
        INSTALLED
            .lock()
            .expect("the seam lock")
            .push((path.clone(), dirs));
        Installed(path)
    }

    /// The directories installed for `home`, else its [`granting_dir`].
    pub(super) fn dirs_for(home: &AssistantHome) -> Vec<PathBuf> {
        let installed = INSTALLED.lock().ok().and_then(|all| {
            all.iter()
                .find(|(path, _)| path == home.path())
                .map(|(_, dirs)| dirs.clone())
        });
        installed.unwrap_or_else(|| vec![granting_dir(home)])
    }

    /// A directory of `home`'s own holding a [`GRANTING`] manifest for it;
    /// one per home, so no two tests share its mutation guard.
    pub(crate) fn granting_dir(home: &AssistantHome) -> PathBuf {
        static ROOT: OnceLock<tempfile::TempDir> = OnceLock::new();
        let root = ROOT.get_or_init(|| tempfile::tempdir().expect("the grants fixture root"));
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        home.path().hash(&mut hasher);
        let dir = root.path().join(format!("{:016x}", hasher.finish()));
        let id = home.id().as_str();
        let manifest = dir.join(format!("{id}.toml"));
        if !manifest.is_file() {
            std::fs::create_dir_all(&dir).expect("the grants fixture dir");
            // Staged, then renamed, so a parallel reader never sees half a file.
            let staged = dir.join(format!("{id}.toml.{}", uuid::Uuid::new_v4()));
            std::fs::write(&staged, GRANTING.replace("{id}", id)).expect("write the fixture");
            std::fs::rename(&staged, &manifest).expect("place the fixture");
        }
        dir
    }
}
