//! Project-context ingestion — load the `CLAUDE.md` hierarchy for prompt
//! injection (#1033, #12707).
//!
//! Why: A Claude-Code-compatible harness must give the PM and every sub-agent
//! the same instructions a human Claude Code session sees. Claude Code loads
//! the user file `~/.claude/CLAUDE.md` and every `CLAUDE.md` from the
//! filesystem root down to the working directory, concatenated so the closer
//! file comes later and wins. The parity prompt assembler (#1032) accepts one
//! verbatim project-context section; this module builds it.
//! What: [`load_project_context`] collects the layers in Claude Code order
//! (user, then each ancestor directory outer to inner, then the project
//! directory; in each directory `CLAUDE.md`, `.claude/CLAUDE.md`, then
//! `CLAUDE.local.md`), skips what `claudeMdExcludes` names, reads them, and
//! returns them with every warning the load produced. The project directory's
//! files are never truncated. A total budget ([`MAX_CONTEXT_BYTES`]) guards
//! against a runaway user or parent file: the user file and the outermost
//! parents are cut first. Each cut or unreadable file leaves a note in the
//! text and a warning naming the file; the callers carry the warnings to the
//! run report and the session event log.
//! Test: `project_context::tests`.
//!
//! Semantics source: `docs/design/trusty-code/tui/state-and-session.md`
//! ("Memory files") and the Claude Code row of
//! `docs/research/trusty-code-harness-compatibility-study-2026-09-14.md` §4;
//! the worktree and exclude rules port trusty-mpm's
//! `core::ancestor_claude_md` and `core::claude_md_excludes`.
//! Not implemented here: `@path` imports, `.claude/rules/`, the managed-policy
//! `CLAUDE.md`, on-demand subdirectory files, and tm's per-project recorded
//! excludes (`launch_keys::recorded_claude_md_excludes`).
//!
//! [`load_project_context`]: crate::project_context::load_project_context
//! [`MAX_CONTEXT_BYTES`]: crate::project_context::MAX_CONTEXT_BYTES

mod excludes;
mod worktree;

pub use excludes::EXCLUDES_KEY;

use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Total byte budget for the user and parent-directory layers combined with
/// the project layer.
///
/// Why: A stray multi-megabyte `CLAUDE.md` in `$HOME` or `/` would otherwise
/// be prepended to every turn. #12707: the budget no longer cuts the project
/// file, which the old 16 KiB cap truncated.
/// What: 128 KiB. Project-directory files count against it but are kept whole;
/// the remainder is filled innermost parent first, then outward, then the user
/// file.
/// Test: `over_budget_warning_names_the_truncated_file`,
/// `project_file_over_16_kib_is_kept_whole`.
pub const MAX_CONTEXT_BYTES: usize = 128 * 1024;

/// Canonical filename for Claude-Code memory files.
const CLAUDE_MD: &str = "CLAUDE.md";

/// The personal, uncommitted memory file loaded after `CLAUDE.md` (#12707).
const CLAUDE_LOCAL_MD: &str = "CLAUDE.local.md";

/// trusty-mpm's managed `CLAUDE_CONFIG_DIR`, under its crate config dir.
/// See `crates/trusty-mpm/src/core/trusty_tools_config.rs::managed_claude_config_dir`.
const MANAGED_CLAUDE_CONFIG_SUBDIR: &str = "claude-config";

/// Where a loaded memory file sits in the hierarchy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayerScope {
    /// `~/.claude/CLAUDE.md` — the user's instructions for all projects.
    User,
    /// A memory file in a directory above the project.
    Parent,
    /// A file in the project directory itself; never truncated.
    Project,
}

impl LayerScope {
    /// The label rendered in the `Contents of <path> (<label>)` header.
    fn label(self) -> &'static str {
        match self {
            LayerScope::User => "user instructions for all projects",
            LayerScope::Parent => "parent-directory instructions",
            LayerScope::Project => "project instructions",
        }
    }
}

/// One memory file as it will be injected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextLayer {
    /// The file the content came from.
    pub path: PathBuf,
    /// Its place in the hierarchy.
    pub scope: LayerScope,
    /// The injected text, possibly truncated or replaced by a note.
    pub content: String,
    /// The file's size on disk, in bytes.
    pub bytes: u64,
}

/// The loaded hierarchy plus every warning it produced.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectContext {
    /// Layers in injection order: user, parents outer to inner, project.
    pub layers: Vec<ContextLayer>,
    /// One human-readable line per truncated, dropped, unreadable or lossily
    /// decoded file, naming the path.
    pub warnings: Vec<String>,
}

impl ProjectContext {
    /// Render the layers as one prompt section; `None` when nothing loaded.
    ///
    /// What: each layer as `Contents of <path> (<scope>):` + blank line + body,
    /// layers joined by a blank line, in load order.
    /// Test: `user_parent_and_project_files_load_in_order`.
    pub fn render(&self) -> Option<String> {
        if self.layers.is_empty() {
            return None;
        }
        let parts: Vec<String> = self
            .layers
            .iter()
            .map(|l| {
                format!(
                    "Contents of {} ({}):\n\n{}",
                    l.path.display(),
                    l.scope.label(),
                    l.content
                )
            })
            .collect();
        Some(parts.join("\n\n"))
    }
}

/// Inputs to [`load_project_context_with`], injectable for tests.
#[derive(Debug, Clone)]
pub struct LoadOptions {
    /// The user's home directory; `None` skips the user layer.
    pub home: Option<PathBuf>,
    /// trusty-mpm's managed `CLAUDE_CONFIG_DIR`, whose `settings.json` is one
    /// `claudeMdExcludes` layer; `None` skips it.
    pub managed_config_dir: Option<PathBuf>,
    /// Highest directory the ancestor walk probes; `None` walks to `/`.
    pub ceiling: Option<PathBuf>,
    /// Total byte budget; see [`MAX_CONTEXT_BYTES`].
    pub budget: usize,
}

impl LoadOptions {
    /// The real home and managed config dirs, no ceiling, [`MAX_CONTEXT_BYTES`].
    pub fn from_env() -> Self {
        Self {
            home: dirs::home_dir(),
            managed_config_dir: trusty_common::crate_config::crate_config_dir("trusty-mpm")
                .map(|d| d.join(MANAGED_CLAUDE_CONFIG_SUBDIR)),
            ceiling: None,
            budget: MAX_CONTEXT_BYTES,
        }
    }
}

/// Load the `CLAUDE.md` hierarchy for `project_root`.
///
/// Why: The single entry point the `run-task` handler and the task executor
/// use to obtain the context section and the warnings they must surface.
/// What: [`load_project_context_with`] under [`LoadOptions::from_env`]. The
/// caller renders with [`ProjectContext::render`] and reports `warnings`.
/// Test: `loaded_context_is_positioned_after_agent_prompt`.
pub fn load_project_context(project_root: &Path) -> ProjectContext {
    load_project_context_with(project_root, &LoadOptions::from_env())
}

/// Collect, read and budget every memory file for `project_root`.
///
/// Why: #12707 — tcode read one file and cut it at 16 KiB, so the user file,
/// parent files and the tail of a large project file never reached the model.
/// What: candidates in order — `<home>/.claude/CLAUDE.md`; for each ancestor
/// from the outermost down, `CLAUDE.md`, `.claude/CLAUDE.md`, `CLAUDE.local.md`;
/// then the project's `CLAUDE.md`, the first of `.trusty-code/` → `.claude/` →
/// `.open-mpm/` `CLAUDE.md` (#5426), and `CLAUDE.local.md`. A path named by
/// `claudeMdExcludes` is skipped. A nested slot candidate that exists but is
/// unreadable is still a candidate, so it warns. A path is loaded once even when reachable
/// twice. A linked worktree nested in its checkout skips the checkout and the
/// directories between, and reads the checkout's settings for excludes.
/// Blank files add no layer. Then [`apply_budget`].
/// Test: `user_parent_and_project_files_load_in_order`,
/// `claude_local_md_loads_after_claude_md`,
/// `excluded_ancestor_file_is_skipped`, `worktree_resolves_like_main_checkout`,
/// `user_file_is_loaded_once_when_project_is_under_home`,
/// `unreadable_nested_claude_md_is_a_context_warning`,
/// `excluded_unreadable_nested_claude_md_warns_nothing`.
pub fn load_project_context_with(project_root: &Path, opts: &LoadOptions) -> ProjectContext {
    let root = canonical(project_root);
    let home = opts.home.as_deref().map(canonical);
    let mut candidates: Vec<(PathBuf, LayerScope)> = Vec::new();

    if let Some(home) = &home {
        candidates.push((home.join(".claude").join(CLAUDE_MD), LayerScope::User));
    }

    // #12707: every ancestor, outer to inner, minus a nested worktree's checkout.
    let resolution = worktree::resolve(&root, home.as_deref());
    let ceiling = opts.ceiling.as_deref().map(canonical);
    let mut ancestors: Vec<&Path> = Vec::new();
    let walk_from = (ceiling.as_deref() != Some(root.as_path())).then(|| root.ancestors().skip(1));
    for dir in walk_from.into_iter().flatten() {
        if !resolution.skipped.iter().any(|s| s == dir) {
            ancestors.push(dir);
        }
        if ceiling.as_deref() == Some(dir) {
            break;
        }
    }
    for dir in ancestors.into_iter().rev() {
        candidates.push((dir.join(CLAUDE_MD), LayerScope::Parent));
        candidates.push((dir.join(".claude").join(CLAUDE_MD), LayerScope::Parent));
        candidates.push((dir.join(CLAUDE_LOCAL_MD), LayerScope::Parent));
    }

    candidates.push((root.join(CLAUDE_MD), LayerScope::Project));
    // #5426: one resolver for the nested project slot.
    let nested =
        crate::paths::resolve_project_entry(&root, CLAUDE_MD, crate::paths::EntryKind::File);
    // #12707: an unreadable nested file is a candidate, so `read_layer` warns.
    for path in nested.unreadable {
        candidates.push((path, LayerScope::Project));
    }
    if nested.source != crate::paths::ConfigSource::Default {
        candidates.push((nested.path, LayerScope::Project));
    }
    candidates.push((root.join(CLAUDE_LOCAL_MD), LayerScope::Project));

    // #12707: honour `claudeMdExcludes` from the layers trusty-mpm merges.
    let settings_root = resolution.owner.as_deref().unwrap_or(&root);
    let excluded = excludes::merged_excludes(&excludes::settings_layers(
        settings_root,
        home.as_deref(),
        opts.managed_config_dir.as_deref(),
    ));

    let mut ctx = ProjectContext::default();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    for (path, scope) in candidates {
        if !path.is_file()
            || excludes::is_excluded(&path, &excluded)
            || !seen.insert(canonical(&path))
        {
            continue;
        }
        // #12707: project files are read whole; others at most budget + 1 bytes.
        let cap = (scope != LayerScope::Project).then_some(opts.budget);
        if let Some(layer) = read_layer(path, scope, cap, &mut ctx.warnings) {
            ctx.layers.push(layer);
        }
    }
    apply_budget(&mut ctx, opts.budget);
    ctx
}

/// Read one memory file into a layer, or `None` when it is blank.
///
/// Why: #12707 — an unreadable or non-UTF-8 file must never vanish with only a
/// log line, and a huge ancestor file must not be read whole.
/// What: reads at most `cap + 1` bytes when `cap` is set (the budget cuts the
/// rest), decodes lossily, and warns when bytes were replaced. A read failure
/// warns and yields a layer holding `[<path> could not be read: <error>]`.
/// Test: `unreadable_project_file_leaves_a_note_and_a_warning`,
/// `non_utf8_project_file_is_decoded_lossily`,
/// `huge_parent_file_is_read_only_to_the_budget`.
fn read_layer(
    path: PathBuf,
    scope: LayerScope,
    cap: Option<usize>,
    warnings: &mut Vec<String>,
) -> Option<ContextLayer> {
    let read = || -> std::io::Result<(Vec<u8>, u64)> {
        let file = std::fs::File::open(&path)?;
        let total = file.metadata()?.len();
        let limit = cap.map_or(u64::MAX, |c| c as u64 + 1);
        let mut bytes = Vec::new();
        file.take(limit).read_to_end(&mut bytes)?;
        Ok((bytes, total))
    };
    let shown = path.display().to_string();
    let (content, bytes) = match read() {
        Ok((raw, total)) => {
            let text = String::from_utf8_lossy(&raw).into_owned();
            let cut = (raw.len() as u64) < total;
            if !cut && std::str::from_utf8(&raw).is_err() {
                warn(
                    warnings,
                    format!("{shown} is not valid UTF-8; invalid bytes were replaced"),
                );
            }
            (text, total)
        }
        Err(err) => {
            warn(warnings, format!("could not read {shown}: {err}"));
            (format!("[{shown} could not be read: {err}]"), 0)
        }
    };
    (!content.trim().is_empty()).then_some(ContextLayer {
        path,
        scope,
        content,
        bytes,
    })
}

/// Fit the non-project layers into what the project layer leaves of `budget`.
///
/// Why: #12707 — a runaway user or parent file must not swamp the prompt, and
/// the project file must never be cut. The closer file wins, so the outer
/// files are cut first.
/// What: project layers are kept whole (a warning when they alone exceed the
/// budget). The rest are visited innermost first; a layer that fits is kept,
/// one that partly fits is truncated with a note, and one that does not fit is
/// replaced by an omission note. Every cut warns with the file path.
/// Test: `over_budget_warning_names_the_truncated_file`,
/// `over_budget_user_file_is_dropped_first`.
fn apply_budget(ctx: &mut ProjectContext, budget: usize) {
    let project_bytes: usize = ctx
        .layers
        .iter()
        .filter(|l| l.scope == LayerScope::Project)
        .map(|l| l.content.len())
        .sum();
    if project_bytes > budget {
        warn(
            &mut ctx.warnings,
            format!(
                "project instructions are {project_bytes} bytes, over the {budget}-byte \
                 budget; kept whole, every user and parent file dropped"
            ),
        );
    }
    let mut remaining = budget.saturating_sub(project_bytes);
    for layer in ctx.layers.iter_mut().rev() {
        if layer.scope == LayerScope::Project {
            continue;
        }
        if layer.content.len() <= remaining {
            remaining -= layer.content.len();
            continue;
        }
        let total = layer.bytes;
        let path = layer.path.display().to_string();
        if remaining > 0 {
            layer.content = truncate_with_note(&layer.content, remaining, &path, total);
            warn(
                &mut ctx.warnings,
                format!(
                    "truncated {path} to {remaining} of {total} bytes: over the {budget}-byte instruction budget"
                ),
            );
            remaining = 0;
        } else {
            layer.content = format!("[{path} omitted: over the {budget}-byte instruction budget]");
            warn(
                &mut ctx.warnings,
                format!(
                    "dropped {path} ({total} bytes): over the {budget}-byte instruction budget"
                ),
            );
        }
    }
}

/// Record a warning and log it.
fn warn(warnings: &mut Vec<String>, message: String) {
    tracing::warn!(target: "trusty_code::project_context", "{message}");
    warnings.push(message);
}

/// `path` canonicalized, or unchanged when it cannot be (missing, denied).
fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Truncate `content` to at most `max_bytes`, appending a provenance note when
/// clipping occurs.
///
/// Why: A bounded layer must remain valid UTF-8 and must tell the model it is
/// reading a partial file.
/// What: Within budget, `content` unchanged. Otherwise cut at the largest
/// UTF-8 char boundary `<= max_bytes` and append
/// `"\n\n[<label> truncated to N bytes of <total> total]"`.
/// Test: `oversized_context_is_truncated_with_note`,
/// `within_budget_is_returned_verbatim`, `truncation_respects_utf8_boundary`.
fn truncate_with_note(content: &str, max_bytes: usize, label: &str, total: u64) -> String {
    if content.len() <= max_bytes {
        return content.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !content.is_char_boundary(end) {
        end -= 1;
    }
    let kept = &content[..end];
    format!("{kept}\n\n[{label} truncated to {end} bytes of {total} total]")
}

#[cfg(test)]
mod tests;
