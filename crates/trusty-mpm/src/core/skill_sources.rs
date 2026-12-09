//! External git skill sources: config, validation and sync state (#10184).
//!
//! Why: a team's shared skills repo had no path into a tm session except a
//! hand copy into `~/.trusty-mpm/skills/`, which never updates. A source
//! declared once in `config.toml` lets tm clone it and refresh the copies.
//! What: the `[skills.sources.<name>]` table (`url`, optional `ref`, optional
//! `path`) read in registration order, the checks every value passes before
//! any git call, and the per-source sync state that `tm doctor` reads. The
//! clone-and-copy engine is [`crate::core::skill_sources_sync`].
//! Test: `skill_sources_tests.rs`.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Directory under the tm root that holds the source clones and state.
pub const SOURCES_DIR: &str = "skill-sources";
/// Sync-state file name inside [`SOURCES_DIR`].
pub const STATE_FILE: &str = "state.json";
/// Provenance marker written into every skill directory tm copied.
///
/// Hidden, so the skill deployer never carries it to a deploy target.
pub const PROVENANCE_FILE: &str = ".trusty-mpm-skill-source.json";
/// A source last synced longer ago than this is reported stale.
pub const STALE_AFTER_HOURS: i64 = 24 * 7;

/// Errors from reading, validating or syncing skill sources.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum SkillSourceError {
    /// A configured value failed validation; no git call was made.
    #[error("invalid skill source: {0}")]
    Invalid(String),
    /// `config.toml` could not be read, parsed or written.
    #[error("skill source config: {0}")]
    Config(String),
    /// A git operation failed.
    #[error("git: {0}")]
    Git(String),
    /// Filesystem failure.
    #[error("I/O: {0}")]
    Io(#[from] std::io::Error),
    /// The skill ownership ledger could not be read or written.
    #[error("skill manifest: {0}")]
    Manifest(#[from] trusty_agents_common::agents::manifest::ManifestError),
}

/// Result alias for this module.
pub type Result<T> = std::result::Result<T, SkillSourceError>;

/// One `[skills.sources.<name>]` entry.
///
/// Why: the owner ruling makes this a new additive table; the older
/// `SkillsConfig::sources` list keeps its type.
/// What: the table key plus its three values; `unknown_keys` keeps any other
/// key so [`SkillSourceSpec::validate`] can refuse a typo instead of ignoring it.
/// Test: `load_sources_keeps_registration_order`, `validate_rejects_*`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillSourceSpec {
    /// The table key; also the clone directory name.
    pub name: String,
    /// Git URL (`https://`, `ssh://`, `file://` or `user@host:path`).
    pub url: String,
    /// Branch, tag or commit; `None` means the remote default branch.
    pub git_ref: Option<String>,
    /// Sub-directory of the clone holding `<stem>/SKILL.md` directories.
    pub path: Option<String>,
    /// Keys the table carries that the schema does not define.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unknown_keys: Vec<String>,
}

impl SkillSourceSpec {
    /// Check every value before it reaches git or the filesystem.
    ///
    /// Why: `url` and `ref` become git argv entries and `path` joins onto the
    /// clone, so a leading `-`, an unexpected transport or a `..` segment is an
    /// injection or traversal, not a typo.
    /// What: runs [`validate_name`], [`validate_url`], [`validate_ref`] and
    /// [`validate_subpath`]; any unknown key is refused too.
    /// Test: `validate_rejects_option_injection`,
    /// `validate_rejects_unexpected_schemes`, `validate_rejects_path_traversal`,
    /// `validate_accepts_supported_forms`.
    pub fn validate(&self) -> Result<()> {
        validate_name(&self.name)?;
        if let Some(key) = self.unknown_keys.first() {
            return Err(invalid(format!(
                "source `{}` has unknown key `{key}` (expected url, ref, path)",
                self.name
            )));
        }
        validate_url(&self.url)?;
        if let Some(git_ref) = &self.git_ref {
            validate_ref(git_ref)?;
        }
        if let Some(path) = &self.path {
            validate_subpath(path)?;
        }
        Ok(())
    }
}

fn invalid(msg: impl Into<String>) -> SkillSourceError {
    SkillSourceError::Invalid(msg.into())
}

/// Check a source name, which becomes a directory name.
///
/// Test: `validate_rejects_option_injection`.
pub fn validate_name(name: &str) -> Result<()> {
    let ok_chars = name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    let first_ok = name
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric());
    if name.len() > 64 || !ok_chars || !first_ok {
        return Err(invalid(format!(
            "source name `{name}` must be 1-64 of [A-Za-z0-9._-] starting with a letter or digit"
        )));
    }
    Ok(())
}

/// Check a skill directory name before it becomes a user-tier directory.
///
/// Test: `discover_skips_unsafe_and_symlinked_entries`.
pub fn is_safe_stem(stem: &str) -> bool {
    stem.len() <= 128
        && stem
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        && stem
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Check a git URL against the allowed transports.
///
/// Why: git runs `ext::`/`fd::` transports as commands and reads a leading `-`
/// as an option, so only plain transports pass.
/// What: allows `https://`, `ssh://`, `file:///abs` and scp-like
/// `user@host:path`; refuses whitespace, control characters, a leading `-`,
/// and a host or path that starts with `-`. Userinfo (#10184) is refused in
/// every form except a plain ssh user name, so no credential reaches
/// `config.toml`, the state file or any report; error text is redacted.
/// Test: `validate_rejects_option_injection`, `validate_rejects_unexpected_schemes`,
/// `validate_accepts_supported_forms`, `validate_rejects_url_credentials`.
pub fn validate_url(url: &str) -> Result<()> {
    if url.is_empty() || url.len() > 2048 {
        return Err(invalid("url must be 1-2048 characters"));
    }
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(invalid("url contains whitespace or a control character"));
    }
    if let Some(range) = userinfo(url)
        && !plain_ssh_user(url, range)
    {
        return Err(invalid(
            "url carries credentials; only an ssh:// or user@host:path url may name a user, with no password",
        ));
    }
    let shown = redact_url(url);
    if url.starts_with('-') {
        return Err(invalid(format!("url `{shown}` starts with `-`")));
    }
    let host_ok = |rest: &str| {
        let authority = rest.split('/').next().unwrap_or_default();
        let host = authority.rsplit('@').next().unwrap_or_default();
        !host.is_empty() && !host.starts_with('-') && !authority.starts_with('-')
    };
    if let Some(rest) = url.strip_prefix("https://").or(url.strip_prefix("ssh://")) {
        return if host_ok(rest) {
            Ok(())
        } else {
            Err(invalid(format!(
                "url `{shown}` has an empty or `-`-prefixed host"
            )))
        };
    }
    if let Some(rest) = url.strip_prefix("file://") {
        return if rest.starts_with('/') && !rest.contains("/../") && !rest.ends_with("/..") {
            Ok(())
        } else {
            Err(invalid(format!("url `{shown}` must name an absolute path")))
        };
    }
    if !url.contains("://")
        && let Some((user_host, path)) = url.split_once(':')
        && let Some((user, host)) = user_host.split_once('@')
    {
        let word = |s: &str| {
            !s.is_empty()
                && !s.starts_with('-')
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        };
        if word(user) && word(host) && !path.is_empty() && !path.starts_with('-') {
            return Ok(());
        }
    }
    Err(invalid(format!(
        "url `{shown}` is not https://, ssh://, file:///<path> or user@host:path"
    )))
}

/// Byte range of the userinfo in `url` (before the authority's `@`), if any.
fn userinfo(url: &str) -> Option<(usize, usize)> {
    match url.find("://") {
        Some(i) => {
            let start = i + 3;
            let end = url[start..].find('/').map_or(url.len(), |j| start + j);
            url[start..end].rfind('@').map(|at| (start, start + at))
        }
        None => url
            .find('@')
            .filter(|&at| !url[..at].contains('/'))
            .map(|at| (0, at)),
    }
}

/// Whether the userinfo at `range` is a bare ssh user name (no password).
fn plain_ssh_user(url: &str, (start, end): (usize, usize)) -> bool {
    let ssh = url.starts_with("ssh://") || !url.contains("://");
    let user = &url[start..end];
    ssh && !user.is_empty()
        && !user.starts_with('-')
        && user
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// `url` with any userinfo other than a plain ssh user name replaced by `***`.
///
/// Why (#10184): a URL read from a hand-edited `config.toml` is echoed by
/// errors, `tm doctor` and `tm skills source list`.
/// Test: `an_invalid_source_never_prints_url_credentials`.
pub fn redact_url(url: &str) -> String {
    match userinfo(url) {
        Some(range) if !plain_ssh_user(url, range) => {
            format!("{}***{}", &url[..range.0], &url[range.1..])
        }
        _ => url.to_owned(),
    }
}

/// Check a git ref (branch, tag or commit).
///
/// Test: `validate_rejects_option_injection`, `validate_rejects_path_traversal`.
pub fn validate_ref(git_ref: &str) -> Result<()> {
    let chars_ok = git_ref
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'));
    let bad = git_ref.is_empty()
        || git_ref.len() > 200
        || !chars_ok
        || git_ref.starts_with(['-', '/', '.'])
        || git_ref.ends_with(['/', '.'])
        || git_ref.ends_with(".lock")
        || git_ref.contains("..")
        || git_ref.contains("//");
    if bad {
        return Err(invalid(format!(
            "ref `{git_ref}` is not a plain branch, tag or commit"
        )));
    }
    Ok(())
}

/// Check a sub-directory inside the clone.
///
/// What: relative, every component a plain name, no `.git` component. The
/// symlink half of the escape check runs after the clone, in
/// [`resolve_skills_root`].
/// Test: `validate_rejects_path_traversal`.
pub fn validate_subpath(path: &str) -> Result<()> {
    if path.is_empty() || path.len() > 512 || path.contains(['\\', '\0']) {
        return Err(invalid(format!(
            "path `{path}` is empty, too long or has `\\`"
        )));
    }
    let all_normal = Path::new(path)
        .components()
        .all(|c| matches!(c, Component::Normal(name) if name != ".git"));
    if !all_normal || path.starts_with('/') {
        return Err(invalid(format!(
            "path `{path}` must be relative with no `..`, `.` or `.git` segment"
        )));
    }
    Ok(())
}

/// Resolve the skills directory inside a clone and prove it stays inside.
///
/// Why: a validated `path` can still name a symlink in the cloned tree that
/// points outside it.
/// What: canonicalizes `clone/path` and refuses it unless it is a directory
/// under the canonical clone root.
/// Test: `resolve_skills_root_refuses_a_symlink_escape`.
pub fn resolve_skills_root(clone: &Path, path: Option<&str>) -> Result<PathBuf> {
    let root = clone.canonicalize()?;
    let Some(sub) = path else {
        return Ok(root);
    };
    validate_subpath(sub)?;
    let target = root.join(sub).canonicalize()?;
    if !target.starts_with(&root) || !target.is_dir() {
        return Err(invalid(format!(
            "path `{sub}` resolves outside the clone or is not a directory"
        )));
    }
    Ok(target)
}

/// Deserialize `SkillsConfig::sources` from a list or a table.
///
/// Why: `[skills.sources.<name>]` and the older `sources = [..]` list share a
/// key. Without this, a source table would fail the whole `config.toml` parse
/// and reset every setting to its default.
/// What: a list deserializes as before; a table yields an empty list, because
/// [`load_sources`] reads the table itself.
/// Test: `config_with_a_source_table_still_parses`.
pub fn list_or_table<'de, D>(de: D) -> std::result::Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum ListOrTable {
        List(Vec<String>),
        Table(#[allow(dead_code)] BTreeMap<String, serde::de::IgnoredAny>),
    }
    Ok(match ListOrTable::deserialize(de)? {
        ListOrTable::List(list) => list,
        ListOrTable::Table(_) => Vec::new(),
    })
}

/// Read `<root>/config.toml`, or an empty document when it is absent.
fn read_config(root: &Path) -> Result<toml_edit::DocumentMut> {
    let raw = match std::fs::read_to_string(root.join("config.toml")) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    raw.parse::<toml_edit::DocumentMut>()
        .map_err(|e| SkillSourceError::Config(format!("config.toml does not parse: {e}")))
}

/// Read every `[skills.sources.<name>]` entry in registration (file) order.
///
/// What: an absent file, an absent table, or the older list form yields no
/// sources. Values are returned unvalidated; callers run
/// [`SkillSourceSpec::validate`].
/// Test: `load_sources_keeps_registration_order`,
/// `load_sources_ignores_the_legacy_list`.
pub fn load_sources(root: &Path) -> Result<Vec<SkillSourceSpec>> {
    let doc = read_config(root)?;
    let Some(table) = doc
        .get("skills")
        .and_then(|s| s.get("sources"))
        .and_then(toml_edit::Item::as_table_like)
    else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for (name, item) in table.iter() {
        let entry = item.as_table_like();
        let text = |key: &str| {
            entry
                .and_then(|t| t.get(key))
                .and_then(toml_edit::Item::as_str)
                .map(str::to_owned)
        };
        let unknown_keys = entry
            .map(|t| {
                t.iter()
                    .map(|(k, _)| k.to_owned())
                    .filter(|k| !matches!(k.as_str(), "url" | "ref" | "path"))
                    .collect()
            })
            .unwrap_or_else(|| vec!["<not a table>".to_owned()]);
        out.push(SkillSourceSpec {
            name: name.to_owned(),
            url: text("url").unwrap_or_default(),
            git_ref: text("ref"),
            path: text("path"),
            unknown_keys,
        });
    }
    Ok(out)
}

/// Append a validated source to `<root>/config.toml`, keeping every other byte.
///
/// What: refuses an invalid spec, a duplicate name, and a file whose
/// `skills.sources` is the older list form. Writes atomically.
/// Test: `add_source_appends_in_order_and_refuses_duplicates`.
pub fn add_source(root: &Path, spec: &SkillSourceSpec) -> Result<()> {
    spec.validate()?;
    let mut doc = read_config(root)?;
    let skills = doc
        .entry("skills")
        .or_insert_with(implicit_table)
        .as_table_mut()
        .ok_or_else(|| SkillSourceError::Config("`skills` is not a table".into()))?;
    let sources = skills
        .entry("sources")
        .or_insert_with(implicit_table)
        .as_table_mut()
        .ok_or_else(|| {
            SkillSourceError::Config(
                "`skills.sources` is a list; remove it to register git sources".into(),
            )
        })?;
    if sources.contains_key(&spec.name) {
        return Err(invalid(format!(
            "source `{}` is already registered",
            spec.name
        )));
    }
    let mut entry = toml_edit::Table::new();
    entry.insert("url", toml_edit::value(spec.url.as_str()));
    if let Some(git_ref) = &spec.git_ref {
        entry.insert("ref", toml_edit::value(git_ref.as_str()));
    }
    if let Some(path) = &spec.path {
        entry.insert("path", toml_edit::value(path.as_str()));
    }
    sources.insert(&spec.name, toml_edit::Item::Table(entry));
    write_config(root, &doc)
}

/// Remove a source from `<root>/config.toml`; `Ok(false)` when absent.
///
/// Test: `remove_source_drops_the_entry`.
pub fn remove_source(root: &Path, name: &str) -> Result<bool> {
    let mut doc = read_config(root)?;
    let removed = doc
        .get_mut("skills")
        .and_then(|s| s.get_mut("sources"))
        .and_then(toml_edit::Item::as_table_like_mut)
        .and_then(|t| t.remove(name))
        .is_some();
    if removed {
        write_config(root, &doc)?;
    }
    Ok(removed)
}

fn implicit_table() -> toml_edit::Item {
    let mut table = toml_edit::Table::new();
    table.set_implicit(true);
    toml_edit::Item::Table(table)
}

fn write_config(root: &Path, doc: &toml_edit::DocumentMut) -> Result<()> {
    std::fs::create_dir_all(root)?;
    trusty_agents_common::agents::manifest::atomic_write(
        &root.join("config.toml"),
        &doc.to_string(),
    )?;
    Ok(())
}

/// What the last sync of one source did; read by `tm doctor`.
///
/// Why: freshness must come from a success record, so a failed sync can say it
/// failed without looking fresh (the fail-open check).
/// What: `last_success`, `commit` and `skills` move only on success;
/// `last_attempt` and `last_error` move on every attempt.
/// Test: `a_failed_sync_does_not_advance_state`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceState {
    /// URL the recorded success was made from.
    pub url: String,
    /// RFC 3339 time of the last attempt, successful or not.
    pub last_attempt: Option<String>,
    /// RFC 3339 time of the last successful sync.
    pub last_success: Option<String>,
    /// Commit the last successful sync copied from, when known.
    pub commit: Option<String>,
    /// Error of the last attempt; `None` after a success.
    pub last_error: Option<String>,
    /// Skills the last successful sync copied into the user tier.
    pub skills: Vec<String>,
    /// `(skill, winning source)` pairs this source lost to an earlier source.
    pub shadowed: Vec<(String, String)>,
    /// Skills skipped because an operator-authored skill holds the name.
    pub skipped_operator: Vec<String>,
}

/// All sources' sync state, keyed by source name.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourcesState {
    /// Per-source state.
    pub sources: BTreeMap<String, SourceState>,
}

/// Path of the state file under `root`.
pub fn state_path(root: &Path) -> PathBuf {
    root.join(SOURCES_DIR).join(STATE_FILE)
}

/// Load the sync state; an absent file is the empty state.
///
/// Test: `a_failed_sync_does_not_advance_state`.
pub fn load_state(root: &Path) -> Result<SourcesState> {
    match std::fs::read_to_string(state_path(root)) {
        Ok(raw) => serde_json::from_str(&raw)
            .map_err(|e| SkillSourceError::Config(format!("{}: {e}", STATE_FILE))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(SourcesState::default()),
        Err(e) => Err(e.into()),
    }
}

/// Persist the sync state atomically.
pub fn save_state(root: &Path, state: &SourcesState) -> Result<()> {
    let path = state_path(root);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let json =
        serde_json::to_string_pretty(state).map_err(|e| SkillSourceError::Config(e.to_string()))?;
    trusty_agents_common::agents::manifest::atomic_write(&path, &json)?;
    Ok(())
}

#[cfg(test)]
#[path = "skill_sources_tests.rs"]
mod tests;
