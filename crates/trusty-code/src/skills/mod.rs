//! Progressive-disclosure skill discovery for `.claude/skills/` (#2069, vision
//! spec §5.3, Resolved Decision #7).
//!
//! Why: A project's `.claude/skills/` catalog can hold dozens of skills, but
//! any given task only ever invokes a handful of them. Injecting every
//! skill's full Markdown body into the system prompt up front wastes
//! 500-1000+ tokens per session for a 20-skill catalog (spec §5.3 impact
//! estimate) when ~80% of skills are never invoked. Splitting a skill into
//! cheap, always-cached metadata (name + one-line description, ~100 tokens
//! per skill) and an on-demand-loaded body lets the PM/agents see the full
//! catalog for free and pay the body's token cost only for skills they
//! actually use. This module mirrors `agents::discover_agents`'s directory
//! scanning pattern, adapted for the Claude-Code skill layout: one
//! subdirectory per skill, each holding a `SKILL.md` with YAML-ish
//! frontmatter (`name:`, `description:`, …) followed by the Markdown body.
//! What: [`SkillMetadata`] (the cached catalog entry), [`locate_skills_dir`]
//! (resolves `<project_root>/.claude/skills` — the Claude-Code-compatible
//! path; deliberately NOT `~/.trusty-mpm/skills/`), [`discover_skill_metadata`]
//! (scans the directory and parses just the frontmatter of every skill),
//! [`load_skill_body`] (the lazy, on-invoke full-body loader), and
//! [`format_skill_catalog`] (renders the metadata list for prompt injection).
//! [`FsSkillResolver`] implements `tools::traits::SkillResolver` over this
//! discovery layer, giving the tool-registry layer a ready-to-register
//! concrete resolver.
//! `discover_skill_metadata` falls back to the default catalog
//! (`crate::assets::DEFAULT_SKILL_NAMES`, #2895; read from content since
//! #9013) when the disk directory has no skills — a project with no
//! `.claude/skills/` (or an empty one) still gets trusty-mpm's universal
//! skill catalog. No content means no default skills, under one error naming
//! the remedy. Since #12707 (tcode parity S2) disk skills ADD to the default
//! catalog; a disk skill wins only over a default of the same name.
//! Test: `skills::tests::*` — discovery over tempdir fixtures (happy path,
//! missing dir, missing `SKILL.md`, malformed/no-frontmatter file), lazy body
//! load (found + unknown-name), catalog formatting (empty + populated),
//! embedded-fallback threshold, and `FsSkillResolver`'s `SkillResolver` trait
//! conformance.
//!
//! [`SkillMetadata`]: crate::skills::SkillMetadata
//! [`locate_skills_dir`]: crate::skills::locate_skills_dir
//! [`discover_skill_metadata`]: crate::skills::discover_skill_metadata
//! [`load_skill_body`]: crate::skills::load_skill_body
//! [`format_skill_catalog`]: crate::skills::format_skill_catalog
//! [`FsSkillResolver`]: crate::skills::FsSkillResolver

// `pub(crate)`: also reused by `plugins::agents`/`plugins::skills` (#3539)
// — both are generic frontmatter helpers, not skill-specific, so a plugin
// agent's unsupported-field detection and a plugin skill's body-stripping
// share this one parser rather than forking a second copy.
pub(crate) mod frontmatter;
pub mod protocol;

use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::tools::traits::SkillResolver;
use frontmatter::{parse_frontmatter, strip_frontmatter};

/// Cheap, always-cached catalog entry for one discovered skill.
///
/// Why: The PM/agents need to see what skills exist and when to reach for
/// them without paying for every skill's full body up front.
/// What: `name` (frontmatter `name:`, falling back to the skill's directory
/// name) and `description` (frontmatter `description:`, empty string if
/// absent).
/// Test: `discover_skill_metadata_reads_name_and_description`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillMetadata {
    pub name: String,
    pub description: String,
}

/// Errors from lazily loading a skill's full body.
///
/// Why: A named error type lets `SkillResolver::resolve` and the `use_skill`
/// tool distinguish "unknown skill" (an LLM hallucinated a name) from a
/// genuine IO failure, both without panicking.
/// What: `Unknown` — the name is not in the discovered catalog; `Io` — the
/// `SKILL.md` file could not be read even though the name is known.
/// Test: `load_skill_body_rejects_unknown_name`, `load_skill_body_io_error`.
#[derive(Debug, Error)]
pub enum SkillError {
    #[error("skill '{0}' is not in the discovered catalog")]
    Unknown(String),
    #[error("failed to read skill body for '{name}': {source}")]
    Io {
        name: String,
        #[source]
        source: std::io::Error,
    },
    /// #9013: a default skill's text could not be read from content; the
    /// message names the remedy.
    #[error("default skill '{name}' is unavailable: {source}")]
    Content {
        name: String,
        #[source]
        source: trusty_agents_common::agent_content::AgentContentError,
    },
}

/// Locate the skills directory for a project root.
///
/// Why: #2069 pinned this to `.claude/skills/` exactly. #5426 unpins it: Trusty
/// Code owns `<project_root>/.trusty-code/skills/`, and `.claude/skills/` stays
/// readable behind it so a project's existing catalog keeps resolving whether
/// browsed by a human in Claude Code or discovered by `tcode`. It is still
/// explicitly NOT the `~/.trusty-mpm/skills/` path trusty-mpm uses.
/// What: delegates to [`crate::paths::skills_dir`] and keeps its path — the
/// single precedence rule, shared with agents, plugins, and settings. May not
/// exist yet; callers handle absence via `discover_skill_metadata`'s empty-Vec
/// fallback.
/// Test: `locate_skills_dir_is_dot_claude_skills`,
/// `paths::tests::skills_dir_prefers_trusty_code`.
pub fn locate_skills_dir(project_root: &Path) -> PathBuf {
    // #5426: one resolver, not a second copy of the precedence chain.
    crate::paths::skills_dir(project_root).path
}

/// Discover skill metadata from every `<dir>/<skill-name>/SKILL.md`.
///
/// Why: The catalog must be built once, cheaply, from cheap-to-read
/// frontmatter only — the whole point of progressive disclosure is to avoid
/// reading full skill bodies until they are actually invoked. A project that
/// has not yet created `.claude/skills/` (or has created it but left it
/// empty) must not start with zero skills — see the embedded-fallback note
/// below.
/// What: Scans immediate subdirectories of `dir`; a subdirectory without a
/// readable `SKILL.md` is skipped (not an error — mirrors
/// `agents::discover_agents`'s graceful-skip convention). #12707: the result
/// is the disk skills plus every default skill (`embedded_skill_metadata`)
/// whose name no disk skill takes, sorted by `name` — a union, so a project
/// shipping its own skills keeps the defaults. [`load_skill_body`] already
/// reads a default's body from content when the disk has no file for it.
/// Test: `discover_skill_metadata_reads_name_and_description`,
/// `discover_skill_metadata_skips_dir_without_skill_md`,
/// `discover_skill_metadata_falls_back_to_embedded_when_disk_empty`,
/// `discover_skill_metadata_unions_disk_with_defaults`,
/// `discover_skill_metadata_falls_back_to_dirname`.
pub fn discover_skill_metadata(dir: &Path) -> Vec<SkillMetadata> {
    discover_skill_metadata_with_user_tier(dir, &process_user_skill_dirs())
}

/// The process's user-tier skill directories, highest precedence first (#12707).
///
/// What: `crate::paths::mpm::user_tier_dirs("skills")` — an explicitly
/// configured Claude Code user dir's skills (#12779), then trusty-mpm's
/// managed config skills. Read-only.
pub fn process_user_skill_dirs() -> Vec<PathBuf> {
    crate::paths::mpm::user_tier_dirs("skills")
}

/// [`discover_skill_metadata`] with the user-tier directories passed in (#12707).
///
/// What: project skills, then user-tier skills whose name no project skill
/// takes (first directory wins a name), then the defaults no earlier tier
/// takes. A user skill dir without a readable `SKILL.md` is skipped.
/// Test: `skills::user_tier_tests::user_skill_appears_and_precedence_holds`.
pub fn discover_skill_metadata_with_user_tier(
    dir: &Path,
    user_dirs: &[PathBuf],
) -> Vec<SkillMetadata> {
    let disk = union_with_defaults(
        discover_disk_skill_metadata(dir),
        discover_user_skill_metadata(user_dirs),
    );
    union_with_defaults(disk, embedded_skill_metadata())
}

/// Every user-tier skill, first directory winning a name, sorted (#12707).
///
/// Test: `skills::user_tier_tests::user_skill_appears_and_precedence_holds`.
pub(crate) fn discover_user_skill_metadata(user_dirs: &[PathBuf]) -> Vec<SkillMetadata> {
    user_dirs.iter().fold(Vec::new(), |acc, dir| {
        union_with_defaults(acc, discover_disk_skill_metadata(dir))
    })
}

/// `disk` plus every `defaults` entry whose name no `disk` entry takes,
/// sorted by name (#12707, tcode parity S2).
///
/// Why: one place for the disk-wins-per-name rule, shared by the tool-facing
/// catalog and `skills.list`.
/// Test: `discover_skill_metadata_unions_disk_with_defaults`.
pub(crate) fn union_with_defaults(
    disk: Vec<SkillMetadata>,
    defaults: Vec<SkillMetadata>,
) -> Vec<SkillMetadata> {
    let mut out = disk;
    let shadowed: Vec<String> = out.iter().map(|m| m.name.clone()).collect();
    out.extend(defaults.into_iter().filter(|m| !shadowed.contains(&m.name)));
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Scan `dir` for disk skills WITHOUT the embedded-fallback threshold —
/// returns an empty `Vec` for a missing/empty directory rather than
/// substituting `embedded_skill_metadata()` (#3449).
///
/// Why: `protocol::skills_list` needs to distinguish "this project genuinely
/// has zero custom skills" from "here is the bundled catalog" — merging the
/// two (as [`discover_skill_metadata`]'s fallback does, correctly, for the
/// *tool-facing* discovery/prompt-injection path) would mislabel every
/// bundled entry as `tier: "project"` in the catalog endpoint whenever a
/// project's `.claude/skills/` happens to be empty. Factored out of
/// [`discover_skill_metadata`] so the fallback threshold lives in exactly
/// one place; the tool-facing function above is unchanged in behavior.
/// What: identical directory scan/sort to [`discover_skill_metadata`], minus
/// the embedded-fallback branch.
/// Test: `protocol::tests::list_unions_disk_skills_with_bundled_entries`,
/// `protocol::tests::list_returns_bundled_when_projectless`,
/// `protocol::tests::list_returns_bundled_when_disk_empty`.
pub(crate) fn discover_disk_skill_metadata(dir: &Path) -> Vec<SkillMetadata> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        tracing::debug!("skills dir not found or unreadable: {}", dir.display());
        return Vec::new();
    };

    let mut skills: Vec<SkillMetadata> = entries
        .flatten()
        .filter_map(|entry| load_metadata_from_skill_dir(&entry.path()))
        .collect();
    skills.sort_by(|a, b| a.name.cmp(&b.name));
    skills
}

/// Build the default skill catalog from content (#9013).
///
/// Why: The fallback path for `discover_skill_metadata` — parses each default
/// `SKILL.md`'s frontmatter in-memory, exactly as
/// `load_metadata_from_skill_dir` does for a disk file, so the resulting
/// `SkillMetadata` is indistinguishable from a disk-discovered one.
/// What: reads every `crate::assets::DEFAULT_SKILL_NAMES` skill through
/// `crate::assets::content::load_default_skills` and maps each through
/// `parse_frontmatter`, sorted by name. With no content, or a content release
/// lacking a default skill, the catalog is empty under one ERROR per process
/// naming the remedy (ADR-0064: runtime-only, fail closed) — never a partial
/// catalog. `skills.list` reads [`try_embedded_skill_metadata`] instead, so
/// its caller sees the error (#12707).
/// Test: `discover_skill_metadata_falls_back_to_embedded_when_disk_empty`.
pub(crate) fn embedded_skill_metadata() -> Vec<SkillMetadata> {
    try_embedded_skill_metadata().unwrap_or_default()
}

/// [`embedded_skill_metadata`], with the content error returned (#12707).
///
/// Why: `skills.list` must not answer a silently shrunk catalog when a
/// default skill file is missing or invalid.
/// What: the default catalog's metadata over the content resolved for this
/// process; the error is still logged once, as before.
/// Test: `skills::protocol::tests::list_fails_closed_when_a_default_skill_is_missing`.
pub(crate) fn try_embedded_skill_metadata()
-> Result<Vec<SkillMetadata>, trusty_agents_common::agent_content::AgentContentError> {
    const UNAVAILABLE: &str = "tcode's default skills are unavailable";
    let defaults = crate::assets::content::load_default_skills().inspect_err(|e| {
        if !trusty_agents_common::agent_content::report_not_installed(e, UNAVAILABLE) {
            tracing::error!("{UNAVAILABLE}: {e}");
        }
    })?;
    Ok(default_skill_metadata(&defaults))
}

/// The catalog entries of `defaults`, sorted by name (#12707).
///
/// What: each `SKILL.md`'s frontmatter `name:` (else its catalog name) and
/// `description:`.
pub(crate) fn default_skill_metadata(
    defaults: &[crate::assets::content::DefaultSkill],
) -> Vec<SkillMetadata> {
    let mut skills: Vec<SkillMetadata> = defaults
        .iter()
        .map(|embedded| {
            let front = parse_frontmatter(&embedded.skill_md);
            SkillMetadata {
                name: front
                    .get("name")
                    .cloned()
                    .unwrap_or_else(|| embedded.name.to_string()),
                description: front.get("description").cloned().unwrap_or_default(),
            }
        })
        .collect();
    skills.sort_by(|a, b| a.name.cmp(&b.name));
    skills
}

/// Load one skill directory's metadata, if it holds a readable `SKILL.md`.
///
/// Why: Factored out of `discover_skill_metadata` so each rejection reason
/// (not a directory, no `SKILL.md`, unreadable) can be logged distinctly.
/// What: Returns `None` (with a debug log) for anything that is not a skill
/// directory; otherwise parses frontmatter and falls back to the directory
/// name when `name:` is absent.
/// Test: covered via `discover_skill_metadata`'s tests above.
fn load_metadata_from_skill_dir(path: &Path) -> Option<SkillMetadata> {
    if !path.is_dir() {
        return None;
    }
    let dirname = path.file_name()?.to_str()?.to_string();
    let skill_md = path.join("SKILL.md");
    let raw = match std::fs::read_to_string(&skill_md) {
        Ok(raw) => raw,
        Err(e) => {
            tracing::debug!("skipping skill dir '{dirname}': no readable SKILL.md ({e})");
            return None;
        }
    };
    let front = parse_frontmatter(&raw);
    let name = front.get("name").cloned().unwrap_or(dirname);
    let description = front.get("description").cloned().unwrap_or_default();
    Some(SkillMetadata { name, description })
}

/// Lazily load one skill's full Markdown body (the frontmatter stripped off).
///
/// Why: This is the "on invoke" half of progressive disclosure — the body is
/// read from disk only when a caller (the `use_skill` tool, or a resolver's
/// `resolve`) actually needs it.
/// What: Rejects any `name` not present in `known` (the cached catalog) up
/// front — this doubles as the path-traversal guard, since the join'd path is
/// only ever built from a name the catalog itself already discovered (on disk
/// or embedded). Reads `<skills_dir>/<name>/SKILL.md`; if that read fails
/// (the disk fallback case: `known` came from `embedded_skill_metadata`, so
/// there is no such file) and `name` is a `crate::assets::DEFAULT_SKILL_NAMES`
/// entry, returns that default body from content instead (#2895, #9013); a
/// content failure is `SkillError::Content` naming the remedy. Otherwise
/// propagates the disk `Io` error. Either way, the
/// frontmatter fence is stripped and the body trimmed.
/// Test: `load_skill_body_returns_body_without_frontmatter`,
/// `load_skill_body_rejects_unknown_name`,
/// `load_skill_body_falls_back_to_embedded_when_disk_read_fails`.
pub fn load_skill_body(
    skills_dir: &Path,
    name: &str,
    known: &[SkillMetadata],
) -> Result<String, SkillError> {
    load_skill_body_with_user_tier(skills_dir, &process_user_skill_dirs(), name, known)
}

/// [`load_skill_body`] with the user-tier directories passed in (#12707).
///
/// What: the project file, then the first user-tier `<dir>/<name>/SKILL.md`
/// that reads, then the default body from content.
/// Test: `skills::user_tier_tests::user_skill_appears_and_precedence_holds`.
pub fn load_skill_body_with_user_tier(
    skills_dir: &Path,
    user_dirs: &[PathBuf],
    name: &str,
    known: &[SkillMetadata],
) -> Result<String, SkillError> {
    if !known.iter().any(|m| m.name == name) {
        return Err(SkillError::Unknown(name.to_string()));
    }
    let path = skills_dir.join(name).join("SKILL.md");
    // #12707: a project miss falls through to the user tier, then defaults.
    let user = || {
        user_dirs
            .iter()
            .find_map(|d| std::fs::read_to_string(d.join(name).join("SKILL.md")).ok())
    };
    let raw = match std::fs::read_to_string(&path).map_err(|e| (user(), e)) {
        Ok(raw) | Err((Some(raw), _)) => raw,
        Err((None, source)) => {
            // #9013: the default body is content, read only for a default name.
            let default = crate::assets::content::load_default_skill(name).map_err(|source| {
                SkillError::Content {
                    name: name.to_string(),
                    source,
                }
            })?;
            if let Some(md) = default {
                return Ok(strip_frontmatter(&md).trim().to_string());
            }
            return Err(SkillError::Io {
                name: name.to_string(),
                source,
            });
        }
    };
    Ok(strip_frontmatter(&raw).trim().to_string())
}

/// Render the compact, always-injected skill catalog for prompt assembly.
///
/// Why: This is the entire token-efficiency payoff — a one-line-per-skill
/// listing instead of every skill's full body.
/// What: Returns an empty string when `skills` is empty (callers treat an
/// empty section as "omit it", matching `assemble_system_prompt`'s
/// empty-section-skipping convention). Otherwise a header line plus one
/// `- name: description` line per skill, in the given order (callers pass
/// already name-sorted `Vec`s from `discover_skill_metadata`).
/// Test: `format_skill_catalog_empty_is_empty_string`,
/// `format_skill_catalog_lists_every_skill`.
pub fn format_skill_catalog(skills: &[SkillMetadata]) -> String {
    if skills.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "Available skills (invoke the `use_skill` tool with the skill name to load its full instructions):\n",
    );
    for s in skills {
        out.push_str(&format!("- {}: {}\n", s.name, s.description));
    }
    out.trim_end().to_string()
}

/// Filesystem-backed [`SkillResolver`] over a `.claude/skills/` directory.
///
/// Why: Gives the tool-registry layer (the `use_skill` tool) a ready
/// concrete resolver: metadata is discovered once at construction (cheap,
/// cached); `resolve` reads a single skill's body lazily, on demand.
/// What: Wraps `skills_dir` plus the metadata discovered from it at
/// construction time. `metadata()`/`list()` return the cached catalog;
/// `resolve()` calls `load_skill_body` per invocation.
/// As of #3539 (Phase 1 Claude Code plugin support), also namespaces and
/// resolves plugin skills (`<plugin>:<name>`) — see `plugins::skills`,
/// which this struct delegates to additively (never suppressing, never
/// suppressed by, the project/embedded threshold above).
/// Test: `fs_skill_resolver_resolves_known_skill`,
/// `fs_skill_resolver_list_matches_metadata_names`,
/// `fs_skill_resolver_resolve_unknown_returns_none`,
/// `fs_skill_resolver_resolves_namespaced_plugin_skill`,
/// `fs_skill_resolver_metadata_includes_plugin_skills_alongside_project_skill`.
pub struct FsSkillResolver {
    skills_dir: PathBuf,
    metadata: Vec<SkillMetadata>,
    /// The project root recovered from `skills_dir`
    /// (`crate::plugins::project_root_two_levels_up`), or `None` when
    /// `skills_dir` isn't shaped `<root>/.claude/skills` (e.g. a bare
    /// tempdir in a unit test that doesn't exercise plugins). Cached once at
    /// construction so `resolve` never re-derives it per call.
    project_root: Option<PathBuf>,
}

impl FsSkillResolver {
    /// Construct a resolver, eagerly discovering (cheap) metadata.
    ///
    /// Why: Metadata discovery is a directory scan plus frontmatter parsing
    /// only — cheap enough to do once at construction so every later
    /// `metadata()`/`list()` call is a clone of an in-memory `Vec`.
    /// What: Calls `discover_skill_metadata(&skills_dir)`, then additively
    /// extends it with `plugins::skills::discover_plugin_skills` when a
    /// project root can be recovered from `skills_dir` (#3539) — plugin
    /// skills are independent of the project/embedded threshold
    /// `discover_skill_metadata` applies, so they are appended regardless
    /// of whether that call returned the project's own catalog or the
    /// embedded fallback.
    /// Test: `fs_skill_resolver_resolves_known_skill`,
    /// `fs_skill_resolver_metadata_includes_plugin_skills_alongside_project_skill`.
    pub fn new(skills_dir: impl Into<PathBuf>) -> Self {
        let skills_dir = skills_dir.into();
        let mut metadata = discover_skill_metadata(&skills_dir);
        let project_root = crate::plugins::project_root_two_levels_up(&skills_dir);
        if let Some(root) = &project_root {
            metadata.extend(crate::plugins::skills::discover_plugin_skills(root));
        }
        Self {
            skills_dir,
            metadata,
            project_root,
        }
    }
}

impl SkillResolver for FsSkillResolver {
    /// A namespaced `<plugin>:<name>` (the exact shape a plugin skill
    /// listing surfaces, and — via `tools::skill::UseSkillTool` — the exact
    /// shape an LLM's raw `use_skill` argument can be) routes to
    /// `plugins::skills::resolve_plugin_skill_body`, which is itself the
    /// authoritative traversal guard (validates the namespaced shape and
    /// discovered-catalog membership before ever building a path — issue
    /// #3547 CRITICAL 2). This wrapper does not re-validate; it only
    /// recovers the cached `project_root` (`None` short-circuits to `None`
    /// rather than falling through to the plain-name path below, since a
    /// namespaced name is never a valid plain skill name either way).
    fn resolve(&self, name: &str) -> Option<String> {
        if let Some((plugin, skill_name)) = name.split_once(':') {
            return self.project_root.as_deref().and_then(|root| {
                crate::plugins::skills::resolve_plugin_skill_body(root, plugin, skill_name)
            });
        }
        load_skill_body(&self.skills_dir, name, &self.metadata).ok()
    }

    fn list(&self) -> Vec<String> {
        self.metadata.iter().map(|m| m.name.clone()).collect()
    }

    fn metadata(&self) -> Vec<SkillMetadata> {
        self.metadata.clone()
    }
}

// #12707: the user-level skill tier and the no-write-to-MPM-paths proof.
#[cfg(test)]
#[path = "user_tier_tests.rs"]
mod user_tier_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn write_skill(root: &Path, name: &str, frontmatter: &str, body: &str) {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).expect("mkdir skill dir");
        std::fs::write(dir.join("SKILL.md"), format!("{frontmatter}{body}")).expect("write");
    }

    /// `locate_skills_dir` defaults to `.trusty-code/skills` and still finds an
    /// existing `.claude/skills` (#5426).
    ///
    /// Why: pins both halves — the native default (so a clean project needs no
    /// `.claude/`) and the compatibility fallback (so an existing catalog keeps
    /// resolving) — and keeps either from drifting to `~/.trusty-mpm/skills/`.
    /// What: an empty project resolves native; adding `.claude/skills` makes it
    /// win; adding `.trusty-code/skills` takes precedence back.
    /// Test: this function IS the test.
    #[test]
    fn locate_skills_dir_is_dot_claude_skills() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        assert_eq!(
            locate_skills_dir(root),
            root.join(".trusty-code").join("skills"),
            "a clean project must resolve skills under trusty-code's own directory"
        );

        std::fs::create_dir_all(root.join(".claude").join("skills")).expect("mkdir");
        assert_eq!(
            locate_skills_dir(root),
            root.join(".claude").join("skills"),
            "an existing .claude/skills must still resolve"
        );

        std::fs::create_dir_all(root.join(".trusty-code").join("skills")).expect("mkdir");
        assert_eq!(
            locate_skills_dir(root),
            root.join(".trusty-code").join("skills"),
            ".trusty-code/skills must win when both exist"
        );
    }

    /// Discovery reads `name`/`description` from frontmatter for every
    /// skill directory containing a `SKILL.md`.
    ///
    /// Why: This is the core "always cached, cheap" discovery contract.
    /// What: Two skill dirs; asserts both appear, sorted by name, with the
    /// exact frontmatter values.
    /// Test: this test.
    #[test]
    fn discover_skill_metadata_reads_name_and_description() {
        let tmp = tempfile::tempdir().expect("tempdir");
        write_skill(
            tmp.path(),
            "zeta-skill",
            "---\nname: zeta-skill\ndescription: Does zeta things\n---\n",
            "# Zeta\nbody\n",
        );
        write_skill(
            tmp.path(),
            "alpha-skill",
            "---\nname: alpha-skill\ndescription: Does alpha things\n---\n",
            "# Alpha\nbody\n",
        );

        // #12707: the defaults are unioned in; keep only the disk skills.
        let skills: Vec<SkillMetadata> = discover_skill_metadata(tmp.path())
            .into_iter()
            .filter(|s| !crate::assets::content::is_default_skill(&s.name))
            .collect();
        assert_eq!(skills.len(), 2);
        assert_eq!(skills[0].name, "alpha-skill");
        assert_eq!(skills[0].description, "Does alpha things");
        assert_eq!(skills[1].name, "zeta-skill");
        assert_eq!(skills[1].description, "Does zeta things");
    }

    /// A subdirectory with no `SKILL.md` is skipped, not an error.
    ///
    /// Why: `.claude/skills/` may contain scratch or in-progress
    /// directories; discovery must degrade gracefully (no panic).
    /// Test: this test.
    #[test]
    fn discover_skill_metadata_skips_dir_without_skill_md() {
        let tmp = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(tmp.path().join("not-a-skill")).expect("mkdir");
        write_skill(
            tmp.path(),
            "real-skill",
            "---\nname: real-skill\ndescription: A real one\n---\n",
            "body\n",
        );

        // #12707: the defaults are unioned in; keep only the disk skills.
        let skills: Vec<SkillMetadata> = discover_skill_metadata(tmp.path())
            .into_iter()
            .filter(|s| !crate::assets::content::is_default_skill(&s.name))
            .collect();
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].name, "real-skill");
    }

    /// A missing skills directory falls back to the embedded default
    /// catalog, not an empty one (#2895).
    ///
    /// Why: Most projects will not have a `.claude/skills/` dir at all; a
    /// fresh project must still see trusty-mpm's universal skill set rather
    /// than starting with zero skills.
    /// What: Discover from a nonexistent path; expect the full embedded
    /// catalog (tcode's defaults plus the trusty-mpm skills, sorted by name).
    /// Test: this test.
    #[test]
    fn discover_skill_metadata_falls_back_to_embedded_when_disk_empty() {
        let skills = discover_skill_metadata(Path::new("/nonexistent/skills/dir"));
        // #12707: tcode's own defaults plus the trusty-mpm skills.
        assert_eq!(
            skills.len(),
            crate::assets::DEFAULT_SKILL_NAMES.len() + crate::assets::MPM_SKILL_NAMES.len()
        );
        assert!(skills.iter().any(|s| s.name == "systematic-debugging"));
        assert!(
            skills.windows(2).all(|w| w[0].name <= w[1].name),
            "embedded fallback must be sorted by name"
        );
    }

    /// Disk skills add to the defaults; a disk skill wins only over a
    /// default of the same name (#12707, tcode parity S2).
    ///
    /// Why: trusty-tools ships `cargo-commands` on disk, and its agents still
    /// need `verification-before-completion` from the defaults. Before #12707
    /// one disk skill discarded every default.
    /// Test: this test.
    #[test]
    fn discover_skill_metadata_unions_disk_with_defaults() {
        let tmp = tempfile::tempdir().expect("tempdir");
        write_skill(
            tmp.path(),
            "only-skill",
            "---\nname: only-skill\ndescription: The only one\n---\n",
            "body\n",
        );
        write_skill(
            tmp.path(),
            "git-workflow",
            "---\nname: git-workflow\ndescription: project copy\n---\n",
            "body\n",
        );

        let skills = discover_skill_metadata(tmp.path());
        let defaults =
            crate::assets::DEFAULT_SKILL_NAMES.len() + crate::assets::MPM_SKILL_NAMES.len();
        assert_eq!(skills.len(), defaults + 1, "one new name, one shadowed");
        assert!(skills.iter().any(|s| s.name == "only-skill"));
        assert!(
            skills
                .iter()
                .any(|s| s.name == "verification-before-completion")
        );
        let git = skills.iter().filter(|s| s.name == "git-workflow");
        assert_eq!(
            git.map(|s| s.description.as_str()).collect::<Vec<_>>(),
            ["project copy"],
            "the disk copy shadows the default of the same name"
        );
        assert!(skills.windows(2).all(|w| w[0].name <= w[1].name));
    }

    /// A `SKILL.md` with no frontmatter fence falls back to the directory
    /// name and an empty description, rather than being rejected.
    ///
    /// Why: Malformed skill files must degrade gracefully (no panic).
    /// Test: this test.
    #[test]
    fn discover_skill_metadata_falls_back_to_dirname() {
        let tmp = tempfile::tempdir().expect("tempdir");
        write_skill(tmp.path(), "no-frontmatter", "", "# Just a body\n");

        let skills = discover_skill_metadata(tmp.path());
        let found = skills
            .iter()
            .find(|s| s.name == "no-frontmatter")
            .expect("the dirname names the skill");
        assert_eq!(found.description, "");
    }

    /// `load_skill_body` returns the body with frontmatter stripped, for a
    /// name present in the known catalog.
    ///
    /// Why: This is the lazy on-invoke load path.
    /// Test: this test.
    #[test]
    fn load_skill_body_returns_body_without_frontmatter() {
        let tmp = tempfile::tempdir().expect("tempdir");
        write_skill(
            tmp.path(),
            "demo-skill",
            "---\nname: demo-skill\ndescription: Demo\n---\n",
            "# Demo Skill\nFull instructions here.\n",
        );
        let known = discover_skill_metadata(tmp.path());

        let body = load_skill_body(tmp.path(), "demo-skill", &known).expect("load body");
        assert!(body.contains("# Demo Skill"));
        assert!(body.contains("Full instructions here."));
        assert!(!body.contains("description: Demo"));
    }

    /// `load_skill_body` rejects a name absent from the known catalog.
    ///
    /// Why: This is the safety guard against an LLM hallucinating a skill
    /// name — no path is ever built from a name outside the discovered set.
    /// What: `tmp` is an empty tempdir, so `discover_skill_metadata` returns
    /// the embedded-fallback catalog (the 28 names in
    /// `crate::assets::DEFAULT_SKILL_NAMES`, #2895), not a truly empty one;
    /// `"ghost-skill"` is absent from that catalog too, so this now exercises
    /// unknown-name rejection against the embedded fallback rather than an
    /// empty set — the guard behaves identically either way.
    /// Test: this test.
    #[test]
    fn load_skill_body_rejects_unknown_name() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let known = discover_skill_metadata(tmp.path());
        let err = load_skill_body(tmp.path(), "ghost-skill", &known);
        assert!(matches!(err, Err(SkillError::Unknown(_))));
    }

    /// `load_skill_body` falls back to the default catalog when
    /// the disk read fails but the name is a known embedded default (#2895).
    ///
    /// Why: `known` may itself have come from `embedded_skill_metadata` (an
    /// empty disk dir); the body loader must be able to resolve those names
    /// too, not just names discovered from real files.
    /// What: An empty tempdir (so `discover_skill_metadata` returns the
    /// embedded catalog), then `load_skill_body` for a real embedded skill
    /// name returns its body without hitting disk.
    /// Test: this test.
    #[test]
    fn load_skill_body_falls_back_to_embedded_when_disk_read_fails() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let known = discover_skill_metadata(tmp.path());
        let body =
            load_skill_body(tmp.path(), "systematic-debugging", &known).expect("embedded body");
        assert!(!body.trim().is_empty());
        assert!(
            !body.contains("name: systematic-debugging"),
            "frontmatter must be stripped"
        );
    }

    /// `format_skill_catalog` returns an empty string for an empty catalog.
    ///
    /// Why: An empty section must contribute nothing to the assembled
    /// prompt, matching `assemble_system_prompt`'s empty-section-skipping.
    /// Test: this test.
    #[test]
    fn format_skill_catalog_empty_is_empty_string() {
        assert_eq!(format_skill_catalog(&[]), "");
    }

    /// `format_skill_catalog` lists every skill as a `- name: description`
    /// line.
    ///
    /// Why: This is the token-efficient catalog the prompt actually sees.
    /// Test: this test.
    #[test]
    fn format_skill_catalog_lists_every_skill() {
        let skills = vec![
            SkillMetadata {
                name: "alpha".into(),
                description: "First".into(),
            },
            SkillMetadata {
                name: "beta".into(),
                description: "Second".into(),
            },
        ];
        let catalog = format_skill_catalog(&skills);
        assert!(catalog.contains("- alpha: First"));
        assert!(catalog.contains("- beta: Second"));
    }

    /// `FsSkillResolver::resolve` lazily loads a known skill's body.
    ///
    /// Why: Verifies the concrete `SkillResolver` impl end-to-end.
    /// Test: this test.
    #[test]
    fn fs_skill_resolver_resolves_known_skill() {
        let tmp = tempfile::tempdir().expect("tempdir");
        write_skill(
            tmp.path(),
            "demo-skill",
            "---\nname: demo-skill\ndescription: Demo\n---\n",
            "Full body content.\n",
        );
        let resolver = FsSkillResolver::new(tmp.path());
        let body = resolver.resolve("demo-skill").expect("resolve");
        assert!(body.contains("Full body content."));
    }

    /// `FsSkillResolver::list` returns exactly the discovered metadata names.
    ///
    /// Test: this test.
    #[test]
    fn fs_skill_resolver_list_matches_metadata_names() {
        let tmp = tempfile::tempdir().expect("tempdir");
        write_skill(
            tmp.path(),
            "demo-skill",
            "---\nname: demo-skill\ndescription: Demo\n---\n",
            "body\n",
        );
        let resolver = FsSkillResolver::new(tmp.path());
        let names: Vec<String> = resolver.metadata().into_iter().map(|m| m.name).collect();
        assert_eq!(resolver.list(), names);
        // #12707: the disk skill plus every default.
        assert!(names.iter().any(|n| n == "demo-skill"));
        assert_eq!(
            names.len(),
            1 + crate::assets::DEFAULT_SKILL_NAMES.len() + crate::assets::MPM_SKILL_NAMES.len()
        );
    }

    /// `FsSkillResolver::resolve` returns `None` for an unknown skill name.
    ///
    /// Why: Guards against a panic or leaked IO error surfacing through the
    /// trait's `Option`-returning API.
    /// What: `tmp` is an empty tempdir, so the resolver's cached metadata is
    /// the embedded-fallback catalog (the 28 names in
    /// `crate::assets::DEFAULT_SKILL_NAMES`, #2895), not a truly empty one;
    /// `"ghost"` is absent from that catalog too, so this now exercises
    /// unknown-name resolution against the embedded fallback rather than an
    /// empty set.
    /// Test: this test.
    #[test]
    fn fs_skill_resolver_resolve_unknown_returns_none() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let resolver = FsSkillResolver::new(tmp.path());
        assert!(resolver.resolve("ghost").is_none());
    }

    /// `FsSkillResolver::resolve` routes a namespaced `<plugin>:<name>` to
    /// the plugin's own `SKILL.md` (issue #3539).
    ///
    /// Why: this is the acceptance criterion for the resolution half of
    /// #3539's skill-namespacing decision — a namespaced skill must
    /// actually load its body via `use_skill`, not just appear in a catalog
    /// listing.
    /// Test: this test.
    #[test]
    fn fs_skill_resolver_resolves_namespaced_plugin_skill() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let skills_dir = tmp.path().join(".claude").join("skills");
        std::fs::create_dir_all(&skills_dir).expect("mkdir");
        write_skill(
            &tmp.path()
                .join(".claude")
                .join("plugins")
                .join("my-plugin")
                .join("skills"),
            "demo-skill",
            "---\nname: demo-skill\n---\n",
            "Plugin skill body.\n",
        );

        let resolver = FsSkillResolver::new(&skills_dir);
        let body = resolver
            .resolve("my-plugin:demo-skill")
            .expect("resolve namespaced plugin skill");
        assert!(body.contains("Plugin skill body."));
    }

    /// `FsSkillResolver`'s cached metadata includes plugin skills ADDITIVELY
    /// alongside a project's own custom skill catalog — the
    /// project-vs-bundled whole-catalog-replacement threshold (PR #3465)
    /// neither suppresses nor is suppressed by the plugin tier (#3539's
    /// locked precedence-interaction requirement).
    ///
    /// Test: this test.
    #[test]
    fn fs_skill_resolver_metadata_includes_plugin_skills_alongside_project_skill() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let skills_dir = tmp.path().join(".claude").join("skills");
        write_skill(
            &skills_dir,
            "project-only-skill",
            "---\nname: project-only-skill\n---\n",
            "body\n",
        );
        write_skill(
            &tmp.path()
                .join(".claude")
                .join("plugins")
                .join("my-plugin")
                .join("skills"),
            "plugin-skill",
            "---\nname: plugin-skill\n---\n",
            "body\n",
        );

        let resolver = FsSkillResolver::new(&skills_dir);
        let names = resolver.list();
        assert!(
            names.contains(&"project-only-skill".to_string()),
            "the project's own custom skill must still be listed, got: {names:?}"
        );
        assert!(
            names.contains(&"my-plugin:plugin-skill".to_string()),
            "the namespaced plugin skill must be listed too, got: {names:?}"
        );
    }
}
