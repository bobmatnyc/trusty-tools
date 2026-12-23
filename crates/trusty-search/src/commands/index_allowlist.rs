//! Handlers for `trusty-search index add` and `trusty-search index list`.
//!
//! Why: issue #767 makes the opt-in allowlist first-class. These commands let
//! users explicitly approve a path for indexing (`add`) and inspect what is
//! currently approved (`list`), forming the only sanctioned path to registering
//! a new index under the default-deny model.
//!
//! What: thin wrappers around `crate::allowlist` helpers that validate against
//! the hard sensitive-path denylist, write/read
//! `~/.config/trusty-search/indexes.toml`, and print human-readable output.
//!
//! Test: `cargo run -- index add /srv/my-project` writes the allowlist then
//! prints a confirmation; `cargo run -- index list` shows what is in the file.

use anyhow::{Context, Result};
use colored::Colorize;
use std::path::{Path, PathBuf};

use crate::allowlist::{
    add_to_allowlist, sensitive_classes, AllowlistConfig, AllowlistEntry, SensitiveClass,
};

/// Typed error returned by `add_to_allowlist_checked`, replacing the previous
/// string-match heuristic.
///
/// Why (issue #795): the old `handle_allowlist_add` distinguished denylist
/// from I/O errors by inspecting the error message string for "sensitive
/// pattern" or "sensitive home".  String-matching is fragile — a message
/// wording change silently broke the branch.  A typed enum makes the
/// distinction reliable and lets callers handle each case without parsing.
///
/// What: two variants — `Denied` carries the human-readable reason string from
/// `is_denied`; `Io` wraps the underlying `anyhow::Error` for all other
/// failures (file I/O, TOML parse, rename).
///
/// Test: `handle_allowlist_add` exercises the `Denied` path when called with a
/// sensitive path; the `Io` path is exercised when the config directory is
/// unwriteable.
#[derive(Debug)]
pub enum AllowlistAddError {
    /// The path matched a hard-denylist pattern.
    Denied(String),
    /// Any other failure (I/O, TOML parse, atomic rename).
    Io(anyhow::Error),
}

impl std::fmt::Display for AllowlistAddError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AllowlistAddError::Denied(reason) => write!(f, "denied: {reason}"),
            AllowlistAddError::Io(e) => write!(f, "{e:#}"),
        }
    }
}

impl std::error::Error for AllowlistAddError {}

/// Try to add `entry` to the allowlist, returning a typed error.
///
/// Why: extracted from `handle_allowlist_add` to provide a typed error that
/// callers can match without inspecting message strings (issue #795).
/// #13137: `allow_sensitive_path` is the user's per-root approval and now
/// overrides EVERY denylist class, so it is stored on the entry together with
/// the classes it overrode. Every later gate honours it for this exact root.
/// What: without the opt-in, a denied path returns `Denied` with a reason that
/// names the flag. With it, the matched classes are recorded on the entry
/// (`allow_sensitive_path` is set only when at least one class matched) and
/// the entry is written. Returns the matched classes. `allowlist_path` is
/// injectable for tests; `None` uses the real path.
/// Test: `add_with_opt_in_records_credential_class`,
/// `add_without_opt_in_refuses_credential_root_and_names_flag`.
fn add_to_allowlist_checked(
    mut entry: AllowlistEntry,
    allow_sensitive_path: bool,
    allowlist_path: Option<&Path>,
) -> std::result::Result<Vec<SensitiveClass>, AllowlistAddError> {
    if !allow_sensitive_path {
        // #10364, #13137: every refusal names `--allow-sensitive-path`.
        if let Some(reason) = crate::allowlist::is_denied_hinting_flag(&entry.path) {
            return Err(AllowlistAddError::Denied(reason));
        }
        add_to_allowlist(entry, allowlist_path).map_err(AllowlistAddError::Io)?;
        return Ok(Vec::new());
    }
    // #13137: `add_to_allowlist` re-applies the strict denylist, so the opt-in
    // path writes the config directly.
    let classes = sensitive_classes(&entry.path);
    entry.allow_sensitive_path = !classes.is_empty();
    entry.sensitive_classes = classes.clone();
    let path = allowlist_path
        .map(Path::to_path_buf)
        .unwrap_or_else(AllowlistConfig::default_path);
    let mut cfg = AllowlistConfig::load_from(&path).map_err(AllowlistAddError::Io)?;
    cfg.upsert(entry);
    cfg.save_to(&path).map_err(AllowlistAddError::Io)?;
    Ok(classes)
}

/// The warning `index add --allow-sensitive-path` prints for the credential class.
///
/// Why (#13137): a credential-style folder can hold secrets, and search
/// results from it can be sent to a model provider by an MCP client or chat.
/// What: `Some(text)` naming the class when `classes` holds
/// [`SensitiveClass::CredentialName`], else `None`.
/// Test: `add_with_opt_in_records_credential_class`.
fn credential_warning(classes: &[SensitiveClass]) -> Option<String> {
    classes.contains(&SensitiveClass::CredentialName).then(|| {
        format!(
            "this folder matches the {} class of the sensitive-path denylist. \
             Search results from this folder can leave this machine through the \
             model provider (an MCP client or chat).",
            SensitiveClass::CredentialName.label()
        )
    })
}

/// Handle `trusty-search index add <path>`.
///
/// Why: gives users a clear, auditable way to approve a path for indexing.
/// Validates against the hard denylist before writing to avoid silently
/// persisting a sensitive path. After writing, informs the user of the next
/// step (`trusty-search index <path>`).
/// What: resolves the path to an absolute form, calls `add_to_allowlist_checked`
/// (which uses the typed `AllowlistAddError` instead of string-matching),
/// prints a confirmation to stdout, plus the overridden classes and the
/// credential warning when the opt-in applied (#13137). #13170: stores the
/// `--download-cloud-docs` budget on the entry and prints it.
/// Test: `add_with_opt_in_records_credential_class` covers the write;
/// `add_stores_the_download_budget_on_the_exact_entry`.
pub async fn handle_allowlist_add(
    path: PathBuf,
    name: Option<String>,
    allow_sensitive_path: bool,
    download_cloud_docs: Option<u64>,
) -> Result<()> {
    // Resolve relative paths against CWD so "." or "src" work as expected.
    let absolute = if path.is_absolute() {
        path.clone()
    } else {
        std::env::current_dir()
            .context("could not determine current directory")?
            .join(&path)
    };

    // Canonicalise (resolve symlinks) so the stored path is stable.
    let canonical = std::fs::canonicalize(&absolute)
        .with_context(|| format!("could not resolve path '{}'", absolute.display()))?;

    let entry = AllowlistEntry {
        path: canonical.clone(),
        name: name.clone(),
        // #13170: set only here, by the user's own `index add`.
        download_cloud_docs,
        ..AllowlistEntry::default()
    };

    // `add_to_allowlist_checked` validates against the denylist before writing
    // and returns a typed error (issue #795: replaces string-match heuristic).
    match add_to_allowlist_checked(entry, allow_sensitive_path, None) {
        Ok(classes) => {
            let basename = canonical
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "<unnamed>".to_string());
            let display_name = name.as_deref().unwrap_or(&basename);
            println!(
                "{} '{}' added to allowlist: {}",
                "✓".green(),
                display_name.bold(),
                canonical.display()
            );
            if !classes.is_empty() {
                let labels: Vec<&str> = classes.iter().map(|c| c.label()).collect();
                println!(
                    "  Sensitive-path approval stored for this exact folder (overrides: {}).",
                    labels.join(", ")
                );
            }
            if let Some(warning) = credential_warning(&classes) {
                eprintln!("{} {warning}", "warning:".yellow());
            }
            if let Some(line) = download_note(download_cloud_docs) {
                println!("  {line}");
            }
            println!(
                "  Run {} to register and index it.",
                format!("trusty-search index {}", canonical.display()).cyan()
            );
        }
        Err(AllowlistAddError::Denied(reason)) => {
            anyhow::bail!("{} {}", "denied:".red(), reason);
        }
        Err(AllowlistAddError::Io(e)) => {
            return Err(e).context("could not write to allowlist");
        }
    }
    Ok(())
}

/// #13170: the `index add` line stating the cloud-download budget.
///
/// What: `Some(text)` naming the budget in GiB when one is set.
/// Test: `download_note_names_the_budget`.
pub(super) fn download_note(budget: Option<u64>) -> Option<String> {
    budget.map(|bytes| {
        format!(
            "Cloud-only documents in this folder will be downloaded up to {:.1} GiB \
             (also its index byte budget); skips are counted in index status.",
            bytes as f64 / (1u64 << 30) as f64
        )
    })
}

/// Handle `trusty-search index list [--json]`.
///
/// Why: the allowlist is the single source of truth for "what may be indexed";
/// `index list` makes that truth inspectable from the command line.
/// What: loads `~/.config/trusty-search/indexes.toml` and prints every entry.
/// With `--json`, emits a JSON array of objects matching the TOML schema.
/// Test: run after `index add`; assert the path appears in the output.
pub async fn handle_allowlist_list(json: bool) -> Result<()> {
    let cfg = AllowlistConfig::load().context("could not load allowlist")?;
    let allowlist_path = AllowlistConfig::default_path();

    if json {
        let entries: Vec<serde_json::Value> = cfg
            .entries
            .iter()
            .map(|e| {
                serde_json::json!({
                    "path": e.path,
                    "name": e.name,
                    "exclude": e.exclude,
                    "extensions": e.extensions,
                    "skip_kg": e.skip_kg,
                    // #13137: the per-root opt-in and the classes it overrode.
                    "allow_sensitive_path": e.allow_sensitive_path,
                    "sensitive_classes": e.sensitive_classes,
                    // #13170: the cloud-download budget in bytes, or null.
                    "download_cloud_docs": e.download_cloud_docs,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&entries)?);
        return Ok(());
    }

    if cfg.entries.is_empty() {
        println!(
            "{} Allowlist is empty — nothing can be indexed (default-deny).",
            "ℹ".yellow()
        );
        println!(
            "  Use {} to approve a path.",
            "trusty-search index add <path>".cyan()
        );
        println!("  Config: {}", allowlist_path.display());
        return Ok(());
    }

    println!(
        "{} {} path{} in allowlist ({})",
        "✓".green(),
        cfg.entries.len(),
        if cfg.entries.len() == 1 { "" } else { "s" },
        allowlist_path.display()
    );
    for entry in &cfg.entries {
        let name_part = match &entry.name {
            Some(n) => format!(" ({})", n.bold()),
            None => String::new(),
        };
        let extras: Vec<String> = {
            let mut v = Vec::new();
            if entry.skip_kg {
                v.push("skip_kg".into());
            }
            if entry.allow_sensitive_path {
                v.push("allow_sensitive_path".into());
            }
            if let Some(bytes) = entry.download_cloud_docs {
                v.push(format!("download_cloud_docs: {bytes}"));
            }
            if !entry.exclude.is_empty() {
                v.push(format!("exclude: {}", entry.exclude.join(",")));
            }
            if !entry.extensions.is_empty() {
                v.push(format!("ext: {}", entry.extensions.join(",")));
            }
            v
        };
        let extras_part = if extras.is_empty() {
            String::new()
        } else {
            format!(" [{}]", extras.join(", "))
        };
        println!("  {}{}{}", entry.path.display(), name_part, extras_part);
    }
    Ok(())
}

#[cfg(test)]
#[path = "index_allowlist_tests.rs"]
mod tests;
