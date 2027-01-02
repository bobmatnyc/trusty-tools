//! Where an approved `save_markdown` `category` save lands (#12795).
//!
//! Why: #12795 criterion 1 — after the owner's yes the assistant writes one
//! markdown file at `<assistant>/media/<kind>/<doc-id>.md`. The model names
//! the kind (the `category` argument); it must never name a place outside
//! that tree, and the doc id comes from code, never from the model.
//! What: [`project_root`] is the instance's `config.toml` `project_dir`, else
//! the instance home (the ask engine's own rule), canonicalised.
//! [`validate_category`] admits one plain lower-case directory name and
//! refuses a traversal, an absolute path, a hidden or an upper-case name.
//! [`doc_id`] is `<title-slug>-<first 8 hex of the SHA-256 of the saved
//! bytes>`. [`ProjectTarget`] is `<root>/media/<kind>/<doc-id>.md`;
//! [`write_new`] creates `media` and the kind directory, refuses a symlink at
//! either, checks each still sits directly under its parent, and writes the
//! file create-new with `O_NOFOLLOW`, so an existing file or a symlink is
//! never written through. [`write_new_recorded`] runs that write through the
//! file store writer when the instance has a store (a `project_dir`), so the
//! save is recorded as the assistant's, not as an outside change.
//! Test: `crate::ask::tests::approved_save_tests` — the whole module.

use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use crate::assistants::AssistantHome;
use crate::assistants::project::read_home_config;
use crate::attachments::markdown::file_name_for;
use crate::filestore::{FileStore, FileStoreError, Options, RecordedWriteError, write_recorded};

/// Longest category (kind) name accepted.
pub const MAX_CATEGORY_CHARS: usize = 64;

/// The directory under the project root that holds every kind directory.
pub const MEDIA_DIR: &str = "media";

/// Hex characters of the content hash a doc id carries.
pub const DOC_ID_HASH_CHARS: usize = 8;

/// What follows the relative path in [`ProjectTarget::check_free`]'s
/// refusal of a file already on disk; `gated::already_saved` reads it back.
pub const ALREADY_SAVED: &str = "` is already saved with this exact text";

/// `raw` when it is one plain lower-case directory name for a kind.
///
/// Why: #12795 — the kind is the only part of the path the model names, so
/// it must not climb out of `media/`; one case only, so `Briefs` and
/// `briefs` never become two folders on a case-insensitive volume.
/// What: 1 to [`MAX_CATEGORY_CHARS`] lower-case ASCII letters, digits, `-`
/// or `_`, starting with a letter or digit. `..`, `/x`, `a/b`, `.hidden`,
/// `~` and `Briefs` all fail. Every kind lives under `media/`, so a name
/// such as `agents` never meets the home's own directories (#12795: the
/// reserved-name list is gone). Nothing is changed or slugified.
/// Test: `crate::ask::tests::approved_save_tests::a_traversal_or_absolute_category_is_refused_and_nothing_is_written`,
/// `crate::ask::tests::approved_save_tests::kind_names_are_one_lower_case_folder`.
pub fn validate_category(raw: &str) -> Result<String, String> {
    let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    // #12795: lower-case only; `RESERVED` is dropped because kinds sit under `media/`.
    let ok_chars = !raw.is_empty()
        && raw.len() <= MAX_CATEGORY_CHARS
        && plain(raw.as_bytes()[0])
        && raw.bytes().all(|b| plain(b) || b == b'-' || b == b'_');
    if !ok_chars {
        return Err(format!(
            "`category` `{raw}` is not a kind name: use 1 to {MAX_CATEGORY_CHARS} lower-case \
             letters, digits, `-` or `_`, starting with a letter or digit; never a path"
        ));
    }
    Ok(raw.to_string())
}

/// The doc id of a save: `<title-slug>-<sha8>`.
///
/// Why: #12795 — two documents with one title must not collide, and the
/// same bytes must always get the same id, with no counter or store.
/// What: the slug is `file_name_for(title)` without `.md` (a blank title
/// gives `DEFAULT_STEM`); `sha8` is the first [`DOC_ID_HASH_CHARS`]
/// characters of `sha256_hex`, which must be lower-case hex. The result
/// matches `^[a-z0-9-]+-[0-9a-f]{8}$`.
/// Test: `crate::ask::tests::approved_save_tests::a_doc_id_is_the_title_slug_and_a_stable_content_hash`.
pub fn doc_id(title: Option<&str>, sha256_hex: &str) -> Result<String, String> {
    let file = file_name_for(title)?;
    let stem = file.strip_suffix(".md").unwrap_or(&file);
    let sha8 = sha256_hex
        .get(..DOC_ID_HASH_CHARS)
        .filter(|h| {
            h.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
        .ok_or("the content hash is not a SHA-256 hex digest")?;
    Ok(format!("{stem}-{sha8}"))
}

/// The instance's project root, canonical: `config.toml`'s `project_dir`,
/// else the home itself.
/// Test: `crate::ask::tests::approved_save_tests::an_approved_save_lands_in_the_home_media_kind_folder`.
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

/// One saved document: `<root>/media/<kind>/<doc-id>.md`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectTarget {
    /// The canonical project root.
    pub root: PathBuf,
    /// A [`validate_category`] name: the kind.
    pub category: String,
    /// The [`doc_id`] of the saved bytes.
    pub doc_id: String,
    /// `<doc_id>.md`.
    pub file: String,
}

impl ProjectTarget {
    /// The target for kind `category`, `title` and the saved bytes'
    /// SHA-256 hex under `root`; validates all three.
    pub fn new(
        root: PathBuf,
        category: &str,
        title: Option<&str>,
        sha256_hex: &str,
    ) -> Result<Self, String> {
        let category = validate_category(category)?;
        let doc_id = doc_id(title, sha256_hex)?;
        let file = format!("{doc_id}.md");
        Ok(Self {
            root,
            category,
            doc_id,
            file,
        })
    }

    /// `media/<kind>`, the kind directory relative to the root.
    fn relative_dir(&self) -> String {
        format!("{MEDIA_DIR}/{}", self.category)
    }

    /// `media/<kind>/<doc-id>.md`, the path the owner approves.
    pub fn relative(&self) -> String {
        format!("{}/{}", self.relative_dir(), self.file)
    }

    /// The `media` directory.
    pub fn media_dir(&self) -> PathBuf {
        self.root.join(MEDIA_DIR)
    }

    /// The kind directory.
    pub fn dir(&self) -> PathBuf {
        self.media_dir().join(&self.category)
    }

    /// The absolute file path.
    pub fn path(&self) -> PathBuf {
        self.dir().join(&self.file)
    }

    /// `Err` when something is already at the file path, or `media` or the
    /// kind is not a plain directory; checked before a proposal, so the
    /// owner is never asked to approve a save that cannot land.
    pub fn check_free(&self) -> Result<(), String> {
        for (dir, label) in [
            (self.media_dir(), MEDIA_DIR.to_string()),
            (self.dir(), self.relative_dir()),
        ] {
            if let Ok(meta) = std::fs::symlink_metadata(&dir)
                && !meta.is_dir()
            {
                return Err(format!(
                    "`{label}` in the project is not a plain directory; nothing was saved"
                ));
            }
        }
        match std::fs::symlink_metadata(self.path()) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("`{}` cannot be checked: {e}", self.relative())),
            // #12795: the doc id carries the content hash, so a clash means identical bytes.
            Ok(_) => Err(format!(
                "`{}{ALREADY_SAVED}. Nothing was saved",
                self.relative()
            )),
        }
    }
}

/// Create `dir` if absent and return it canonical; refuse a symlink or
/// non-directory there, and a directory whose canonical parent is not
/// `parent`.
fn plain_dir_under(dir: &Path, parent: &Path, label: &str) -> Result<PathBuf, String> {
    match std::fs::create_dir(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(format!("`{label}` could not be created: {e}")),
    }
    let meta = std::fs::symlink_metadata(dir).map_err(|e| e.to_string())?;
    // #12795: a symlinked `media` or kind directory could point anywhere; never followed.
    if !meta.is_dir() {
        return Err(format!("`{label}` in the project is not a plain directory"));
    }
    let real = dir.canonicalize().map_err(|e| e.to_string())?;
    if real.parent() != Some(parent) {
        return Err(format!("`{label}` resolves outside the project root"));
    }
    Ok(real)
}

/// Write `bytes` as a new file at `target`; never overwrites.
///
/// What: creates `<root>/media` and then `<root>/media/<kind>` if absent
/// (#12795); refuses either when it is a symlink or its canonical parent is
/// not the root (for `media`) or the canonical `media` (for the kind); opens
/// the file create-new with `O_NOFOLLOW` and mode 0644, writes and syncs it,
/// and removes it again when the write fails.
/// Test: `crate::ask::tests::approved_save_tests::an_approved_category_save_writes_the_approved_bytes_once`,
/// `crate::ask::tests::approved_save_tests::a_symlinked_category_is_refused_after_approval`.
pub fn write_new(target: &ProjectTarget, bytes: &[u8]) -> Result<PathBuf, String> {
    let media = plain_dir_under(&target.media_dir(), &target.root, MEDIA_DIR)?;
    let real = plain_dir_under(
        &media.join(&target.category),
        &media,
        &target.relative_dir(),
    )?;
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

/// The file store an approved save of `target` is recorded in: `None` when
/// the instance has no `project_dir`.
///
/// Why: #14804 — a store that cannot record the save must refuse it before
/// a proposal is made or an approval is used, never after.
/// What: [`FileStore::for_home`]; any error but a missing `project_dir`, or a
/// store whose root is not `target`'s, is a refusal naming that no approval
/// was used.
/// Test: `crate::ask::tests::approved_save_tests::a_file_store_failure_before_the_write_leaves_the_approval_unused`.
pub fn save_store(
    home: &AssistantHome,
    target: &ProjectTarget,
) -> Result<Option<FileStore>, String> {
    let store = match FileStore::for_home(home) {
        Ok(store) => store,
        Err(FileStoreError::NoProjectDir { .. }) => return Ok(None),
        Err(e) => {
            return Err(format!(
                "the file store cannot record this save ({e}); nothing was saved and no approval was used"
            ));
        }
    };
    if store.root() != target.root {
        return Err(
            "the project root is not the file store's root; nothing was saved and no approval was used"
                .into(),
        );
    }
    Ok(Some(store))
}

/// Why [`write_new_recorded`]'s closure stopped.
enum Stage {
    /// `permit` refused; nothing was written.
    Permit(String),
    /// The permission was used, then the write failed.
    Write(String),
}

/// `permit` then [`write_new`], recorded in `store` as `who = assistant`.
///
/// Why: an approved category save lands in the store; written past the file
/// store writer, the next scan would record it as an outside change. #14804:
/// the approval is used only once the record's lock is held, so a store or
/// lock failure leaves it unused.
/// What: with no store, `permit` then a plain [`write_new`]. Otherwise
/// [`write_recorded`] takes the lock, then runs `permit` (which uses the
/// approval) and the write; a lock not taken runs neither. A save that
/// landed but was not recorded returns its path and a warning, because the
/// file is there; the next scan then records it as `outside`.
/// Test: `crate::ask::tests::approved_save_tests::an_approved_category_save_is_recorded_as_the_assistants`,
/// `crate::ask::tests::approved_save_tests::a_file_store_failure_before_the_write_leaves_the_approval_unused`,
/// `crate::ask::tests::approved_save_tests::a_save_that_lands_unrecorded_is_reported_in_the_reply`.
pub fn write_new_recorded(
    store: Option<&FileStore>,
    target: &ProjectTarget,
    bytes: &[u8],
    permit: impl FnOnce() -> Result<(), String>,
) -> Result<(PathBuf, Option<String>), String> {
    let used = |e: String| format!("{e}; the permission was used; a new approval is needed");
    let Some(store) = store else {
        permit()?;
        return write_new(target, bytes).map(|p| (p, None)).map_err(used);
    };
    let rel = target.relative();
    let write = || {
        permit().map_err(Stage::Permit)?;
        write_new(target, bytes).map_err(Stage::Write)
    };
    match write_recorded(store, &rel, &Options::default(), write) {
        Ok((path, _)) => Ok((path, None)),
        // #14804: no lock, so `permit` never ran and the approval is unused.
        Err(RecordedWriteError::NotStarted(e)) => Err(format!(
            "the file store could not record this save ({e}); nothing was saved and the approval was not used"
        )),
        Err(RecordedWriteError::Write(Stage::Permit(e))) => Err(e),
        Err(RecordedWriteError::Write(Stage::Write(e))) => Err(used(e)),
        // #14804: the Fail-Open check — a landed, unrecorded save is reported.
        Err(RecordedWriteError::NotRecorded(e)) => {
            tracing::warn!(file = %rel, error = %e, "ask: a saved category file was not recorded in the file store");
            Ok((
                target.path(),
                Some(format!(
                    "saved, but the file store did not record it ({e}); its next scan records it as outside"
                )),
            ))
        }
    }
}

/// Remove a partly written file, logging a failure.
fn remove_partial(path: &Path) {
    if let Err(e) = std::fs::remove_file(path) {
        tracing::warn!(path = %path.display(), error = %e, "ask: a partly written category file could not be removed");
    }
}
