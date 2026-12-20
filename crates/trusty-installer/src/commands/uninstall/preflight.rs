//! Preflight for `tctl uninstall`: read-only, and run under `--dry-run` too (#13842).
//!
//! Why: a copy tctl did not install (Homebrew, a dev build) must stop the run
//! before anything changes, and a corrupt record must be refused rather than
//! rewritten. Deciding both before step 2 is what makes "exit 2 before any
//! change" true.
//! What: [`run`] loads the install record, checks each recorded path names the
//! member's file or symlink, classifies every PATH hit as tctl-owned, a mise
//! shim or foreign, and reads cargo's install metadata.
//! Test: `uninstall_tests.rs` (`foreign_copy_*`, `corrupt_record_*`,
//! `recorded_path_*`, `mise_shim_*`).

use std::path::{Path, PathBuf};

use serde::Serialize;

use super::steps::PREFLIGHT;
use super::{Host, Step};
use crate::commands::deployment_record::{load, RecordLoad};

/// Who put a PATH hit there.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum HitClass {
    /// The recorded path, `$CARGO_HOME/bin` or `~/.local/bin`.
    TctlOwned,
    /// A mise shim; `mise reshim` clears it.
    MiseShim,
    /// Anything else: Homebrew, a dev build. The run stops.
    Foreign,
}

/// One copy of the member on PATH.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct PathHit {
    /// Where `which` found it.
    pub(crate) path: PathBuf,
    /// Who owns it.
    pub(crate) class: HitClass,
}

/// What preflight found; the later steps act on it.
#[derive(Clone, Debug)]
pub(crate) struct Preflight {
    /// Every PATH hit, first first. None is [`HitClass::Foreign`].
    pub(crate) hits: Vec<PathHit>,
    /// The member's recorded binary paths, each checked to name its file.
    pub(crate) recorded: Vec<PathBuf>,
    /// Whether cargo's install metadata lists the member's crate.
    pub(crate) cargo_lists: bool,
}

impl Preflight {
    /// The preflight row of the report.
    pub(crate) fn step(&self) -> Step {
        if self.hits.is_empty() && self.recorded.is_empty() {
            return Step::noop(PREFLIGHT, "nothing on PATH and nothing recorded".into());
        }
        let hits: Vec<String> = self
            .hits
            .iter()
            .map(|h| format!("{} ({})", h.path.display(), class_word(h.class)))
            .collect();
        let hits = if hits.is_empty() {
            "nothing on PATH".to_owned()
        } else {
            format!("on PATH: {}", hits.join(", "))
        };
        Step::done(
            PREFLIGHT,
            format!("{hits}; {} recorded path(s)", self.recorded.len()),
        )
    }
}

fn class_word(class: HitClass) -> &'static str {
    match class {
        HitClass::TctlOwned => "tctl-owned",
        HitClass::MiseShim => "mise shim",
        HitClass::Foreign => "foreign",
    }
}

/// Runs preflight; `Err` stops the run with exit 2 before any change.
///
/// What: refuses an unresolvable or corrupt record, a recorded path that does
/// not name a `member` file or symlink, a foreign copy on PATH (naming every
/// one), and unreadable cargo metadata.
/// Test: `foreign_copy_on_path_exits_2_before_any_change_13842`,
/// `corrupt_record_is_refused_not_rewritten_13842`,
/// `recorded_path_not_naming_the_member_is_refused_13842`.
pub(crate) fn run(host: &Host<'_>, member: &str) -> Result<Preflight, String> {
    let recorded = recorded_paths(host, member)?;
    let hits: Vec<PathHit> = host
        .which_all(member)
        .into_iter()
        .map(|path| PathHit {
            class: classify(host, &path, &recorded),
            path,
        })
        .collect();
    let foreign: Vec<String> = hits
        .iter()
        .filter(|h| h.class == HitClass::Foreign)
        .map(|h| h.path.display().to_string())
        .collect();
    if !foreign.is_empty() {
        return Err(format!(
            "a {member} tctl did not install is on PATH: {}. Nothing was changed. Remove it \
             (for example `brew uninstall {member}`, or delete the dev build), then rerun",
            foreign.join(", ")
        ));
    }
    let cargo_lists = match host.cargo_home() {
        Some(cargo_home) => cargo_lists(cargo_home, member)?,
        None => false,
    };
    Ok(Preflight {
        hits,
        recorded,
        cargo_lists,
    })
}

/// The member's recorded binary paths, each checked before any delete.
fn recorded_paths(host: &Host<'_>, member: &str) -> Result<Vec<PathBuf>, String> {
    let path = host
        .record_path
        .as_ref()
        .map_err(|why| format!("install record: {why}"))?;
    let record = match load(path) {
        RecordLoad::Absent => return Ok(Vec::new()),
        RecordLoad::Corrupt(why) => {
            return Err(format!(
                "install record unusable ({why}); refused and not rewritten, nothing was \
                 changed. Run `tctl install` to rewrite it, then rerun"
            ));
        }
        RecordLoad::Loaded(record) => record,
    };
    let Some(binaries) = record.members.get(member) else {
        return Ok(Vec::new());
    };
    let names = trusty_common::bin_resolve::installed_binaries(member);
    binaries
        .iter()
        .map(|b| check_recorded(&b.path, &names).map(|()| b.path.clone()))
        .collect()
}

/// `Ok` when `path` names one of `names` and is absent, a regular file or a
/// symlink; a delete may then remove it.
fn check_recorded(path: &Path, names: &[String]) -> Result<(), String> {
    let named = path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| names.iter().any(|x| x == n));
    let kind_ok = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta.file_type().is_file() || meta.file_type().is_symlink(),
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    };
    if named && kind_ok {
        return Ok(());
    }
    Err(format!(
        "the install record names {} for {}, which is not a {} file or symlink; nothing was \
         changed and tctl will not delete it. Remove it by hand, then rerun",
        path.display(),
        names.join("/"),
        names.join("/")
    ))
}

/// Classifies one PATH hit by where it sits, never by where a symlink points.
fn classify(host: &Host<'_>, path: &Path, recorded: &[PathBuf]) -> HitClass {
    let owned_dirs = [host.install_dir.clone(), Some(host.legacy_bin_dir())];
    let in_owned_dir = owned_dirs
        .iter()
        .flatten()
        .any(|dir| path.parent().is_some_and(|p| same_dir(p, dir)));
    if in_owned_dir || recorded.iter().any(|r| same_location(r, path)) {
        HitClass::TctlOwned
    } else if is_mise_shim(host, path) {
        HitClass::MiseShim
    } else {
        HitClass::Foreign
    }
}

/// A shim in a mise shims directory, or a symlink to the `mise` binary.
pub(crate) fn is_mise_shim(host: &Host<'_>, path: &Path) -> bool {
    let in_shims = path
        .parent()
        .is_some_and(|p| host.mise_shim_dirs.iter().any(|d| same_dir(p, d)));
    in_shims
        || std::fs::read_link(path)
            .ok()
            .is_some_and(|target| target.file_name().is_some_and(|n| n == "mise"))
}

/// Two directory paths name one directory (symlinked parents resolved).
pub(crate) fn same_dir(a: &Path, b: &Path) -> bool {
    a == b
        || matches!(
            (std::fs::canonicalize(a), std::fs::canonicalize(b)),
            (Ok(x), Ok(y)) if x == y
        )
}

/// Two file paths name one directory entry, without following the entry.
pub(crate) fn same_location(a: &Path, b: &Path) -> bool {
    a.file_name() == b.file_name()
        && match (a.parent(), b.parent()) {
            (Some(x), Some(y)) => same_dir(x, y),
            _ => false,
        }
}

/// Whether `$CARGO_HOME/.crates2.json` or `.crates.toml` lists `crate_name`.
///
/// What: an absent or empty file lists nothing; one that does not parse is an
/// `Err`, because cargo would refuse it too.
/// Test: `uninstall_tests::cargo_uninstall_runs_only_when_cargo_can_13842`.
pub(crate) fn cargo_lists(cargo_home: &Path, crate_name: &str) -> Result<bool, String> {
    use crate::download::cargo_record::names;
    let read = |file: &str| -> Result<Option<(PathBuf, String)>, String> {
        let path = cargo_home.join(file);
        match std::fs::read_to_string(&path) {
            Ok(text) if text.trim().is_empty() => Ok(None),
            Ok(text) => Ok(Some((path, text))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    };
    if let Some((path, text)) = read(".crates2.json")? {
        let doc: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| format!("{} is not JSON: {e}", path.display()))?;
        let listed = doc
            .get("installs")
            .and_then(serde_json::Value::as_object)
            .is_some_and(|m| m.keys().any(|k| names(k, crate_name)));
        if listed {
            return Ok(true);
        }
    }
    if let Some((path, text)) = read(".crates.toml")? {
        let doc: toml_edit::DocumentMut = text
            .parse()
            .map_err(|e| format!("{} is not TOML: {e}", path.display()))?;
        let listed = doc
            .get("v1")
            .and_then(toml_edit::Item::as_table_like)
            .is_some_and(|t| t.iter().any(|(k, _)| names(k, crate_name)));
        return Ok(listed);
    }
    Ok(false)
}
