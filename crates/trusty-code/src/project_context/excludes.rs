//! Read Claude Code's `claudeMdExcludes` settings key (#12707).
//!
//! Why: `tm doctor --fix` keeps a stray ancestor `CLAUDE.md` (for example a
//! seed-template `~/CLAUDE.md`) out of sessions by adding it to
//! `claudeMdExcludes`. tcode must skip what that key excludes, the same way
//! trusty-mpm reads it.
//! What: a port of the read half of trusty-mpm's `core::claude_md_excludes`
//! (`settings_layers`, `merged_excludes`, `is_excluded`). trusty-code cannot
//! depend on trusty-mpm. The two copies are held together by one shared
//! fixture, `testdata/claude_md_excludes_parity.json`, run through both.
//! See `crates/trusty-mpm/src/core/claude_md_excludes.rs`.
//! Test: `claude_md_excludes_parity_fixture`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// The Claude Code settings key naming memory files a session must skip.
pub const EXCLUDES_KEY: &str = "claudeMdExcludes";

/// The settings files whose `claudeMdExcludes` a session in `project_root` merges.
///
/// What: `<project>/.claude/settings.json`, `<project>/.claude/settings.local.json`,
/// `<home>/.claude/settings.json`, `<managed>/settings.json`, in that order.
/// An absent file contributes nothing.
/// Test: `claude_md_excludes_parity_fixture`.
pub fn settings_layers(
    project_root: &Path,
    home: Option<&Path>,
    managed_config_dir: Option<&Path>,
) -> Vec<PathBuf> {
    let mut layers = vec![
        project_root.join(".claude").join("settings.json"),
        project_root.join(".claude").join("settings.local.json"),
    ];
    if let Some(home) = home {
        layers.push(home.join(".claude").join("settings.json"));
    }
    if let Some(managed) = managed_config_dir {
        layers.push(managed.join("settings.json"));
    }
    layers
}

/// The union of `claudeMdExcludes` across `layers`.
///
/// What: every string entry of the key in every readable layer. An absent,
/// unreadable or non-object file, or a non-array key, contributes nothing.
/// Test: `claude_md_excludes_parity_fixture`.
pub fn merged_excludes(layers: &[PathBuf]) -> BTreeSet<String> {
    layers.iter().flat_map(|p| excludes_in(p)).collect()
}

/// The `claudeMdExcludes` entries in one settings file.
fn excludes_in(path: &Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Vec::new();
    };
    value
        .get(EXCLUDES_KEY)
        .and_then(|v| v.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// Is `path` covered by `excludes`?
///
/// What: `true` on an exact match against the path's display form, or when an
/// entry compiles as a glob that matches it. A non-glob entry is literal only.
/// Test: `claude_md_excludes_parity_fixture`.
pub fn is_excluded(path: &Path, excludes: &BTreeSet<String>) -> bool {
    let shown = path.display().to_string();
    excludes.iter().any(|entry| {
        entry == &shown
            || globset::Glob::new(entry)
                .map(|g| g.compile_matcher().is_match(path))
                .unwrap_or(false)
    })
}
