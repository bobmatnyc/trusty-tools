//! Where an approved `save_markdown` `category` save lands (#12795).
//!
//! Why: #12795 criterion 1 — a finished answer is saved as a file in a named
//! category of the instance's project tree, not only in the conversation's
//! file store. The model names the category; it must never name a place
//! outside that tree.
//! What: [`project_root`] is the instance's `config.toml` `project_dir`, else
//! the instance home (the ask engine's own rule), canonicalised.
//! [`validate_category`] admits one plain directory name and refuses a
//! traversal, an absolute path, a hidden name and the home's own directories.
//! [`ProjectTarget`] is `<root>/<category>/<file>.md`; [`write_new`] creates
//! the category directory, refuses a symlink there, checks the directory
//! still sits directly under the root, and writes the file create-new with
//! `O_NOFOLLOW`, so an existing file or a symlink is never written through.
//! Test: `crate::ask::tests::approved_save_tests` — the whole module.

use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use crate::assistants::AssistantHome;
use crate::assistants::home::{AGENTS_DIR, ATTACHMENTS_DIR, OKG_DIR, STORES_DIR};
use crate::assistants::project::read_home_config;
use crate::attachments::markdown::file_name_for;

/// Longest category name accepted.
pub const MAX_CATEGORY_CHARS: usize = 64;

/// Directory names a category may never take: the instance home's own
/// directories, which are the project root when no `project_dir` is set.
const RESERVED: &[&str] = &[AGENTS_DIR, OKG_DIR, ATTACHMENTS_DIR, STORES_DIR, "skills"];

/// `raw` when it is one plain directory name for a category.
///
/// Why: #12795 — the category is the only part of the path the model names,
/// so it must not climb out of the project tree or into the home's stores.
/// What: 1 to [`MAX_CATEGORY_CHARS`] ASCII letters, digits, `-` or `_`,
/// starting with a letter or digit, and not a [`RESERVED`] name in any case
/// (a macOS volume ignores case). `..`, `/x`, `a/b`, `.hidden` and `~` all
/// fail the character rule. Nothing is changed or slugified.
/// Test: `crate::ask::tests::approved_save_tests::a_traversal_or_absolute_category_is_refused_and_nothing_is_written`.
pub fn validate_category(raw: &str) -> Result<String, String> {
    let ok_chars = !raw.is_empty()
        && raw.len() <= MAX_CATEGORY_CHARS
        && raw.as_bytes()[0].is_ascii_alphanumeric()
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if !ok_chars {
        return Err(format!(
            "`category` `{raw}` is not a category name: use 1 to {MAX_CATEGORY_CHARS} letters, \
             digits, `-` or `_`, starting with a letter or digit; never a path"
        ));
    }
    if RESERVED.iter().any(|r| r.eq_ignore_ascii_case(raw)) {
        return Err(format!(
            "`category` `{raw}` is reserved for the assistant's own files; choose another name"
        ));
    }
    Ok(raw.to_string())
}

/// The instance's project root, canonical: `config.toml`'s `project_dir`,
/// else the home itself.
/// Test: `crate::ask::tests::approved_save_tests::an_approved_category_save_writes_the_approved_bytes_once`.
pub fn project_root(home: &AssistantHome) -> Result<PathBuf, String> {
    let config = read_home_config(home).map_err(|e| e.to_string())?;
    let root = config
        .and_then(|c| c.project_dir)
        .unwrap_or_else(|| home.path().to_path_buf());
    let canonical = root
        .canonicalize()
        .map_err(|e| format!("the project root `{}` cannot be used: {e}", root.display()))?;
    if !canonical.is_dir() {
        return Err(format!(
            "the project root `{}` is not a directory",
            canonical.display()
        ));
    }
    Ok(canonical)
}

/// One category file: `<root>/<category>/<file>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectTarget {
    /// The canonical project root.
    pub root: PathBuf,
    /// A [`validate_category`] name.
    pub category: String,
    /// The file name `file_name_for` made from the title.
    pub file: String,
}

impl ProjectTarget {
    /// The target for `category` and `title` under `root`; validates both.
    pub fn new(root: PathBuf, category: &str, title: Option<&str>) -> Result<Self, String> {
        Ok(Self {
            root,
            category: validate_category(category)?,
            file: file_name_for(title)?,
        })
    }

    /// `<category>/<file>`, the path the owner approves.
    pub fn relative(&self) -> String {
        format!("{}/{}", self.category, self.file)
    }

    /// The category directory.
    pub fn dir(&self) -> PathBuf {
        self.root.join(&self.category)
    }

    /// The absolute file path.
    pub fn path(&self) -> PathBuf {
        self.dir().join(&self.file)
    }

    /// `Err` when something is already at the file path or the category is
    /// not a plain directory; checked before a proposal, so the owner is
    /// never asked to approve a save that cannot land.
    pub fn check_free(&self) -> Result<(), String> {
        match std::fs::symlink_metadata(self.dir()) {
            Ok(meta) if !meta.is_dir() => {
                return Err(format!(
                    "`{}` in the project is not a plain directory; nothing was saved",
                    self.category
                ));
            }
            Ok(_) | Err(_) => {}
        }
        match std::fs::symlink_metadata(self.path()) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("`{}` cannot be checked: {e}", self.relative())),
            Ok(_) => Err(format!(
                "`{}` already exists in the project; use another title. Nothing was saved",
                self.relative()
            )),
        }
    }
}

/// Write `bytes` as a new file at `target`; never overwrites.
///
/// What: creates the category directory if absent; refuses it when it is a
/// symlink or its canonical parent is not the root; opens the file
/// create-new with `O_NOFOLLOW` and mode 0644, writes and syncs it, and
/// removes it again when the write fails.
/// Test: `crate::ask::tests::approved_save_tests::an_approved_category_save_writes_the_approved_bytes_once`,
/// `crate::ask::tests::approved_save_tests::a_symlinked_category_is_refused_after_approval`.
pub fn write_new(target: &ProjectTarget, bytes: &[u8]) -> Result<PathBuf, String> {
    let dir = target.dir();
    match std::fs::create_dir(&dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(format!("`{}` could not be created: {e}", target.category)),
    }
    let meta = std::fs::symlink_metadata(&dir).map_err(|e| e.to_string())?;
    // #12795: a symlinked category could point anywhere; never followed.
    if !meta.is_dir() {
        return Err(format!(
            "`{}` in the project is not a plain directory",
            target.category
        ));
    }
    let real = dir.canonicalize().map_err(|e| e.to_string())?;
    if real.parent() != Some(target.root.as_path()) {
        return Err(format!(
            "`{}` resolves outside the project root",
            target.category
        ));
    }
    let path = real.join(&target.file);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
        .map_err(|e| format!("`{}` could not be created: {e}", target.relative()))?;
    if let Err(e) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        remove_partial(&path);
        return Err(format!("`{}` could not be written: {e}", target.relative()));
    }
    Ok(path)
}

/// Remove a partly written file, logging a failure.
fn remove_partial(path: &Path) {
    if let Err(e) = std::fs::remove_file(path) {
        tracing::warn!(path = %path.display(), error = %e, "ask: a partly written category file could not be removed");
    }
}
