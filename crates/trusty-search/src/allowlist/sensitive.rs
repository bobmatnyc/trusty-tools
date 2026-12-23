//! Denylist classes and the per-root sensitive-path opt-in.
//!
//! Why: authorized user access takes precedence over the denylist (see
//! #13137). `index add --allow-sensitive-path` used to
//! relax only the path-prefix class and was not stored, so a folder under
//! `~/Library` could never be indexed and every later gate re-checked strictly.
//! What: [`SensitiveClass`] names the four denylist classes; [`class_denial`]
//! holds each class's check; [`sensitive_classes`] reports every class a path
//! matches; [`denial_for_root`] is the gate check that honours a stored opt-in.
//! Test: `sensitive_classes_reports_every_matching_class`,
//! `denial_for_root_honours_only_a_flagged_exact_entry` in `sensitive_tests.rs`.

use std::path::Path;

use serde::{Deserialize, Serialize};

use super::sources::{explicit_sensitive_override, AllowlistPaths};
use super::{
    SENSITIVE_COMPONENT_NAMES, SENSITIVE_FILE_NAMES, SENSITIVE_HOME_TOP_DIRS,
    SENSITIVE_PATH_PREFIXES,
};

/// Text appended to a denial that the per-root opt-in can relax.
///
/// #13137: every class is overridable now, so every refusal names the flag.
pub(super) const FLAG_HINT: &str = " (to index this exact folder anyway, approve it with \
     `trusty-search index add --allow-sensitive-path <path>`)";

/// Daemon-surface text for the credential and `.env` classes: no command.
///
/// #13137: a daemon (MCP) response reaches an agent, which should not be
/// handed the command that opens a credential folder; the user approves it.
pub(super) const TERMINAL_HINT: &str = " (refused as sensitive; the user can approve this \
     exact folder from their own terminal)";

/// Which approval pointer a denial carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Hint {
    /// No pointer (log-only callers).
    Off,
    /// The CLI: the full command for every class.
    Cli,
    /// A daemon response: the command only for the home-folder and
    /// path-prefix classes; [`TERMINAL_HINT`] for the others.
    Daemon,
}

impl Hint {
    /// The text appended to a denial of `class`.
    pub(super) fn text(self, class: SensitiveClass) -> &'static str {
        match (self, class) {
            (Hint::Off, _) => "",
            (Hint::Cli, _)
            | (Hint::Daemon, SensitiveClass::HomeTopDir | SensitiveClass::PathPrefix) => FLAG_HINT,
            (Hint::Daemon, _) => TERMINAL_HINT,
        }
    }
}

/// One class of the hard denylist.
///
/// Why: an allowlist entry records which classes its opt-in overrode, and
/// `index add` warns for the credential class only.
/// What: serialised in snake_case on the allowlist entry.
/// Test: `entry_toml_roundtrip_includes_sensitive_fields`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SensitiveClass {
    /// `SENSITIVE_PATH_PREFIXES`: OS temp and app-support prefixes.
    PathPrefix,
    /// `SENSITIVE_COMPONENT_NAMES`: credential-style folder names (`.ssh`, `secrets`).
    CredentialName,
    /// `SENSITIVE_FILE_NAMES`: the `.env` file name.
    SensitiveFileName,
    /// `SENSITIVE_HOME_TOP_DIRS`: `$HOME` and its top folders, `Library` included.
    HomeTopDir,
}

impl SensitiveClass {
    /// Every class, in the order the denylist checks them.
    pub const ALL: [SensitiveClass; 4] = [
        SensitiveClass::PathPrefix,
        SensitiveClass::CredentialName,
        SensitiveClass::SensitiveFileName,
        SensitiveClass::HomeTopDir,
    ];

    /// Plain-language name for messages.
    pub fn label(self) -> &'static str {
        match self {
            SensitiveClass::PathPrefix => "temporary or system folder",
            SensitiveClass::CredentialName => "credential-style folder name",
            SensitiveClass::SensitiveFileName => "secret file name (.env)",
            SensitiveClass::HomeTopDir => "home folder (such as ~/Library or ~/Documents)",
        }
    }
}

/// Return the refusal reason when `path` matches `class`, else `None`.
///
/// What: the four anchored checks documented on [`super::is_denied`], one per
/// class. Paths are compared after `\` → `/` normalisation.
/// Test: exercised through `is_denied`'s tests in `tests.rs`.
pub(super) fn class_denial(path: &Path, class: SensitiveClass) -> Option<String> {
    let normalised = path.to_string_lossy().replace('\\', "/");
    match class {
        SensitiveClass::PathPrefix => SENSITIVE_PATH_PREFIXES
            .iter()
            .find(|prefix| normalised.starts_with(*prefix))
            .map(|prefix| {
                format!(
                    "path '{}' is under sensitive prefix '{prefix}'; indexing refused",
                    path.display()
                )
            }),
        // Whole-component match, so `/Projects/secrets-manager` passes and
        // `/etc/secrets` does not.
        SensitiveClass::CredentialName => path.components().find_map(|component| {
            let std::path::Component::Normal(os_name) = component else {
                return None;
            };
            let name = os_name.to_string_lossy();
            SENSITIVE_COMPONENT_NAMES.contains(&&*name).then(|| {
                format!(
                    "path '{}' contains sensitive component '{name}'; indexing refused",
                    path.display()
                )
            })
        }),
        SensitiveClass::SensitiveFileName => path.file_name().and_then(|fname| {
            let name = fname.to_string_lossy();
            SENSITIVE_FILE_NAMES.contains(&&*name).then(|| {
                format!(
                    "path '{}' has sensitive file name '{name}'; indexing refused",
                    path.display()
                )
            })
        }),
        SensitiveClass::HomeTopDir => {
            let home = home_dir()?;
            let home_str = home.to_string_lossy().replace('\\', "/");
            let rel = normalised.strip_prefix(&*home_str)?;
            // `rel` is "" for $HOME itself, else "/" + the rest.
            let first = rel.trim_start_matches('/').split('/').next().unwrap_or("");
            SENSITIVE_HOME_TOP_DIRS.contains(&first).then(|| {
                format!(
                    "path '{}' is a sensitive home directory; indexing refused",
                    path.display()
                )
            })
        }
    }
}

#[cfg(test)]
thread_local! {
    /// Test-only `$HOME` for this thread, so a test can build a `~/Library`
    /// path under a tempdir without changing the process-wide `HOME`.
    pub(crate) static TEST_HOME: std::cell::RefCell<Option<std::path::PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// `$HOME`, or this thread's test override.
fn home_dir() -> Option<std::path::PathBuf> {
    #[cfg(test)]
    if let Some(home) = TEST_HOME.with(|h| h.borrow().clone()) {
        return Some(home);
    }
    dirs::home_dir()
}

/// Every denylist class `path` matches, in check order.
///
/// Why (#13137): `index add --allow-sensitive-path` records the classes it
/// overrode, and warns when the credential class is among them.
/// Test: `sensitive_classes_reports_every_matching_class`.
pub fn sensitive_classes(path: &Path) -> Vec<SensitiveClass> {
    SensitiveClass::ALL
        .into_iter()
        .filter(|class| class_denial(path, *class).is_some())
        .collect()
}

/// The denylist check a root gate runs, honouring a stored per-root opt-in.
///
/// Why (#13137): each gate (CLI `index`, `validate_root_path`, warm-boot
/// restore, skipped-root recovery, grandfathering) must relax the denylist
/// ONLY for the exact folder the user approved with
/// `index add --allow-sensitive-path`. Descendants, worktrees and
/// project-registry roots never inherit it.
/// What: `prefix_opt_in` keeps the request-body meaning (skip the path-prefix
/// class only). A remaining denial is dropped when
/// [`explicit_sensitive_override`] finds a flagged `Explicit` entry whose
/// canonical path equals `path`'s; otherwise it is returned with [`FLAG_HINT`].
/// Test: `denial_for_root_honours_only_a_flagged_exact_entry`,
/// `request_body_flag_does_not_admit_library`.
pub fn denial_for_root(path: &Path, paths: &AllowlistPaths, prefix_opt_in: bool) -> Option<String> {
    denial_with_hint(path, paths, prefix_opt_in, Hint::Cli)
}

/// [`denial_for_root`] for a daemon (HTTP, socket, MCP) response.
///
/// Why (#13137): an agent reads these responses; the credential and `.env`
/// classes must not hand it the command that approves the folder.
/// What: same gate; the refusal carries [`Hint::Daemon`] text.
/// Test: `daemon_denial_names_the_command_only_for_folder_classes`,
/// `validate_root_path_refuses_library_and_names_flag`.
pub fn daemon_denial_for_root(
    path: &Path,
    paths: &AllowlistPaths,
    prefix_opt_in: bool,
) -> Option<String> {
    denial_with_hint(path, paths, prefix_opt_in, Hint::Daemon)
}

fn denial_with_hint(
    path: &Path,
    paths: &AllowlistPaths,
    prefix_opt_in: bool,
    hint: Hint,
) -> Option<String> {
    let reason = super::is_denied_inner(path, prefix_opt_in, hint)?;
    if explicit_sensitive_override(path, paths) {
        tracing::debug!(
            path = %path.display(),
            "denylist overridden by the root's explicit allow_sensitive_path entry (#13137)"
        );
        return None;
    }
    Some(reason)
}
