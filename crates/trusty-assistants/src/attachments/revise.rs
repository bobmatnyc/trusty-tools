//! In-place revision of a markdown file the assistant saved (#12795).
//!
//! Why: #12453 R4 — a correction must change the file the assistant saved,
//! not write a `<name>.<id>.md` copy beside it. The owner allowed replacing the
//! assistant's own file only; uploads and rows written before #12795 stay
//! write-once.
//! What: [`AttachmentStore::revise_markdown`] rewrites one assistant-written
//! markdown file of a session in place: same path, same row id and stored
//! name, new SHA-256, size and `updated_at`. Before the overwrite, the prior
//! bytes are kept at `<session>/.revisions/<row id>/<n>.md` and recorded in the
//! row's `revisions` (SHA-256, size, time, kept name). At most
//! [`MAX_REVISIONS`] are kept per file; the oldest is pruned under the lock.
//! [`AttachmentStore::restore_revision`] puts a kept revision back the same
//! way, so the bytes it replaces become a revision too and nothing is lost.
//! Every step runs under the session's manifest lock; the new bytes go to a
//! synced temp file renamed onto the same name, so a hard link to an outside
//! file is never written through. A failure leaves the file and the manifest
//! as they were.
//! Test: `super::tests::revise_tests`.

use std::io::Read as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use super::error::AttachmentError;
use super::manifest::{
    ASSISTANT_ORIGIN, Attachment, Document, MANIFEST_FILE, Manifest, ManifestGuard, Revision,
};
use super::markdown::{
    MARKDOWN_MEDIA_TYPE, MAX_MARKDOWN_BYTES, check_markdown, refuse_symlink, write_then_rename,
};
use super::store::{AttachmentStore, hex_digest, is_attachment_id, single_segment};

/// Most prior revisions kept per file; the oldest beyond it is pruned.
pub const MAX_REVISIONS: usize = 10;

/// The directory, inside a session directory, holding kept revisions.
pub const REVISIONS_DIR: &str = ".revisions";

/// One locked session, its manifest document and the row being revised.
struct Locked {
    session_dir: PathBuf,
    manifest: Manifest,
    guard: ManifestGuard,
    document: Document,
    index: usize,
}

/// A [`AttachmentError::NotRevisable`] for `name`.
fn not_revisable(name: &str, reason: &str) -> AttachmentError {
    AttachmentError::NotRevisable {
        name: name.to_string(),
        reason: reason.to_string(),
    }
}

impl AttachmentStore {
    /// Rewrite the assistant-written markdown file `name` of `session_id` in
    /// place with `content`.
    ///
    /// Why: #12795 / #12453 R4 — see the module doc.
    /// What: `name` is a stored name of this session's manifest, never a path.
    /// The size cap and [`check_markdown`] run first. Refused: an unknown name,
    /// a non-markdown row, a row whose `origin` is not the assistant (uploads,
    /// legacy rows), a symlink or non-regular file at the name, and — unless
    /// `read_first` — bytes on disk that no longer match the row (the author
    /// edited it). The prior bytes recorded are the bytes on disk.
    /// Test: `super::tests::revise_tests::a_revise_rewrites_the_same_file_and_keeps_the_prior_bytes`,
    /// `super::tests::revise_tests::a_revise_refuses_paths_uploads_legacy_rows_and_unknown_names`,
    /// `super::tests::revise_tests::an_edited_file_is_revised_only_after_a_read`,
    /// `super::tests::revise_tests::a_failed_revise_leaves_the_file_and_manifest_unchanged`.
    pub fn revise_markdown(
        &self,
        session_id: &str,
        name: &str,
        content: &str,
        read_first: bool,
    ) -> Result<Attachment, AttachmentError> {
        let size = content.len() as u64;
        if size > MAX_MARKDOWN_BYTES {
            return Err(AttachmentError::TooLarge {
                name: name.to_string(),
                size,
                cap: MAX_MARKDOWN_BYTES,
            });
        }
        check_markdown(content).map_err(|reason| AttachmentError::NotMarkdown {
            name: name.to_string(),
            reason,
        })?;
        let locked = self.lock_revisable(session_id, name)?;
        replace_locked(locked, content.as_bytes(), read_first)
    }

    /// Put the kept revision `revision` (`<n>.md`) of `name` back in place.
    ///
    /// Why: #12795 — a kept revision must be restorable, and restoring must
    /// not lose the bytes it replaces.
    /// What: the same row rules as [`Self::revise_markdown`]; the revision must
    /// be listed in the row and its kept bytes must match the recorded
    /// SHA-256. The current bytes become a new revision. #12795: the model
    /// reaches it only through `save_markdown` `restore`, after the owner's
    /// yes (`crate::ask::save_markdown::gated`).
    /// Test: `super::tests::revise_tests::a_kept_revision_is_restored_as_a_new_revision`,
    /// `super::tests::revise_tests::a_restore_refuses_a_revision_name_that_climbs_out`.
    pub fn restore_revision(
        &self,
        session_id: &str,
        name: &str,
        revision: &str,
    ) -> Result<Attachment, AttachmentError> {
        self.restore_revision_bound(session_id, name, revision, None)
    }

    /// [`Self::restore_revision`], refused unless the file's recorded SHA-256
    /// and the revision's recorded SHA-256 are still `expected` (current,
    /// revision) when the lock is held.
    ///
    /// Why: #12795 — an owner approves one restore of one known state; a
    /// revise between the approval and the restore must not be overwritten
    /// by a restore the owner never saw.
    /// What: `None` checks nothing, as [`Self::restore_revision`]; a mismatch
    /// is [`AttachmentError::NotRevisable`] and changes nothing.
    /// Test: `crate::ask::tests::approved_save_tests::a_restore_after_a_newer_revise_is_refused`.
    pub fn restore_revision_bound(
        &self,
        session_id: &str,
        name: &str,
        revision: &str,
        expected: Option<(&str, &str)>,
    ) -> Result<Attachment, AttachmentError> {
        let locked = self.lock_revisable(session_id, name)?;
        let row = &locked.document.attachments[locked.index];
        let Some(kept) = row.revisions.iter().find(|r| r.stored == revision) else {
            return Err(not_revisable(
                name,
                "no revision of that name is kept for it",
            ));
        };
        // #12795: the approved state, checked under the lock.
        if let Some((current, kept_sha)) = expected
            && (row.sha256 != current || kept.sha256 != kept_sha)
        {
            return Err(not_revisable(
                name,
                "it changed after the restore was approved; nothing was restored",
            ));
        }
        let dir = revisions_dir(&locked.session_dir, &row.id);
        // #12795: the manifest is editable; only a `<n>.md` name is joined.
        let Some(stored) = kept_name(&kept.stored) else {
            return Err(AttachmentError::TamperedManifest {
                path: dir,
                id: row.id.clone(),
                reason: format!("its revision name `{revision}` is not `<n>.md`"),
            });
        };
        let path = dir.join(stored);
        let bytes = read_regular(&path, name)?;
        // #12795: the manifest is editable; kept bytes must be the recorded ones.
        if hex_digest(&bytes) != kept.sha256 {
            return Err(AttachmentError::TamperedManifest {
                path,
                id: row.id.clone(),
                reason: format!("its revision `{revision}` does not match its recorded SHA-256"),
            });
        }
        replace_locked(locked, &bytes, true)
    }

    /// Lock `session_id`'s manifest and find the revisable row `name`.
    fn lock_revisable(&self, session_id: &str, name: &str) -> Result<Locked, AttachmentError> {
        let session_dir = self.session_dir(session_id)?;
        // #12795: one stored name, never a path.
        let name = single_segment(name).map_err(|reason| not_revisable(name, &reason))?;
        let unknown = || not_revisable(&name, "no file of that name is saved in this conversation");
        refuse_symlink(&session_dir)?;
        let manifest_path = session_dir.join(MANIFEST_FILE);
        refuse_symlink(&manifest_path)?;
        // The lock creates a manifest; a session with none has nothing to revise.
        if !manifest_path.is_file() {
            return Err(unknown());
        }
        let manifest = Manifest::at(&session_dir, session_id);
        let mut guard = manifest.lock()?;
        let document = manifest.load_locked(&mut guard)?;
        let index = document
            .attachments
            .iter()
            .rposition(|r| r.stored_name == name)
            .ok_or_else(unknown)?;
        let row = &document.attachments[index];
        if row.media_type != MARKDOWN_MEDIA_TYPE {
            return Err(not_revisable(&name, "it is not a markdown file"));
        }
        // #12795: only the assistant's own file; uploads and legacy rows are refused.
        if row.origin.as_deref() != Some(ASSISTANT_ORIGIN) {
            return Err(not_revisable(
                &name,
                "only a file the assistant saved in this conversation can be revised",
            ));
        }
        if !is_attachment_id(&row.id) {
            return Err(AttachmentError::InvalidId(row.id.clone()));
        }
        Ok(Locked {
            session_dir,
            manifest,
            guard,
            document,
            index,
        })
    }
}

/// `<session>/.revisions/<id>`.
fn revisions_dir(session_dir: &Path, id: &str) -> PathBuf {
    session_dir.join(REVISIONS_DIR).join(id)
}

/// The `n` of a kept revision name `<n>.md`.
fn revision_number(stored: &str) -> Option<u64> {
    stored.strip_suffix(".md")?.parse().ok()
}

/// `stored` when it is a kept revision name: `<n>.md` and one path segment.
fn kept_name(stored: &str) -> Option<String> {
    revision_number(stored)?;
    single_segment(stored).ok()
}

/// The bytes of the regular file at `path`, never through a symlink, at most
/// [`MAX_MARKDOWN_BYTES`].
fn read_regular(path: &Path, name: &str) -> Result<Vec<u8>, AttachmentError> {
    let io = |source| AttachmentError::Io {
        path: path.to_path_buf(),
        source,
    };
    // #12795: a symlink at the name is refused, never read or written through.
    refuse_symlink(path)?;
    let file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(not_revisable(name, "its file is missing"));
        }
        Err(e) => return Err(io(e)),
    };
    let meta = file.metadata().map_err(io)?;
    if !meta.is_file() {
        return Err(not_revisable(name, "it is not a regular file"));
    }
    if meta.len() > MAX_MARKDOWN_BYTES {
        return Err(AttachmentError::TooLarge {
            name: name.to_string(),
            size: meta.len(),
            cap: MAX_MARKDOWN_BYTES,
        });
    }
    let mut bytes = Vec::new();
    file.take(MAX_MARKDOWN_BYTES)
        .read_to_end(&mut bytes)
        .map_err(io)?;
    Ok(bytes)
}

/// Keep the bytes now at the row's file, write `new` in their place, record
/// both, prune past [`MAX_REVISIONS`]; undo the file writes if the manifest
/// write fails. If that undo fails too, the kept copy stays and the error
/// names it ([`AttachmentError::UndoFailed`]).
/// Test: `super::tests::revise_tests::a_failed_undo_keeps_the_prior_bytes_and_names_where`,
/// `super::tests::revise_tests::a_prune_skips_a_revision_name_that_climbs_out`,
/// `super::tests::revise_tests::a_kept_file_left_by_a_failed_undo_is_never_overwritten`.
fn replace_locked(
    mut locked: Locked,
    new: &[u8],
    read_first: bool,
) -> Result<Attachment, AttachmentError> {
    let session_dir = locked.session_dir.clone();
    let row = &locked.document.attachments[locked.index];
    let target = session_dir.join(&row.stored_name);
    let prior = read_regular(&target, &row.stored_name)?;
    let prior_sha = hex_digest(&prior);
    // #12795: an author edit on disk is overwritten only after this ask read it.
    if (prior.len() as u64 != row.size || prior_sha != row.sha256) && !read_first {
        return Err(AttachmentError::EditedSinceSaved {
            name: row.stored_name.clone(),
        });
    }
    let kept_dir = revisions_dir(&session_dir, &row.id);
    for dir in [session_dir.join(REVISIONS_DIR), kept_dir.clone()] {
        refuse_symlink(&dir)?;
    }
    std::fs::create_dir_all(&kept_dir).map_err(|source| AttachmentError::Io {
        path: kept_dir.clone(),
        source,
    })?;
    let mut next = row
        .revisions
        .iter()
        .filter_map(|r| revision_number(&r.stored))
        .max()
        .unwrap_or(0)
        + 1;
    // #12795: a kept file the manifest does not list (left by a failed undo)
    // may be the only copy of earlier bytes; its number is never reused.
    while std::fs::symlink_metadata(kept_dir.join(format!("{next}.md"))).is_ok() {
        next += 1;
    }
    let stored = format!("{next}.md");
    let kept_path = kept_dir.join(&stored);
    let temp_id = || uuid::Uuid::new_v4().simple().to_string();
    // #12795: the prior bytes are kept before the file is touched.
    write_then_rename(&kept_dir, &kept_path, &temp_id(), &prior)?;
    if let Err(e) = write_then_rename(&session_dir, &target, &temp_id(), new) {
        remove_quietly(&kept_path);
        return Err(e);
    }

    let now = chrono::Utc::now().to_rfc3339();
    let row = &mut locked.document.attachments[locked.index];
    row.size = new.len() as u64;
    row.sha256 = hex_digest(new);
    row.updated_at = Some(now.clone());
    row.revisions.push(Revision {
        sha256: prior_sha,
        size: prior.len() as u64,
        replaced_at: now,
        stored,
    });
    let excess = row.revisions.len().saturating_sub(MAX_REVISIONS);
    // #12795: at most MAX_REVISIONS kept; the oldest go first.
    let pruned: Vec<Revision> = row.revisions.drain(..excess).collect();
    let row = row.clone();
    if let Err(e) = store_manifest(&mut locked) {
        // The row still names the prior bytes: put them back.
        // #12795: the kept copy is removed only once the prior bytes are back.
        if let Err(undo) = undo_write(&session_dir, &target, &temp_id(), &prior) {
            tracing::warn!(path = %target.display(), kept = %kept_path.display(), manifest_error = %e, error = %undo, "attachments: a failed revise could not restore the prior bytes; they stay at the kept path");
            return Err(AttachmentError::UndoFailed {
                path: target,
                kept: kept_path,
                source: Box::new(e),
            });
        }
        remove_quietly(&kept_path);
        return Err(e);
    }
    for old in pruned {
        // #12795: a tampered name is never joined into a path.
        match kept_name(&old.stored) {
            Some(name) => remove_quietly(&kept_dir.join(name)),
            None => {
                tracing::warn!(stored = %old.stored, "attachments: a pruned revision name is not `<n>.md`; no file removed")
            }
        }
    }
    locked.manifest.hydrate(row)
}

#[cfg(test)]
thread_local! {
    /// #12795 test seam: when set, the manifest write after the rename and
    /// the undo that follows it both fail, as they can together on ENOSPC.
    pub(super) static FAIL_MANIFEST_AND_UNDO: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// The injected failure of [`FAIL_MANIFEST_AND_UNDO`], when set.
fn injected(path: &Path) -> Result<(), AttachmentError> {
    #[cfg(test)]
    if FAIL_MANIFEST_AND_UNDO.with(std::cell::Cell::get) {
        return Err(AttachmentError::Io {
            path: path.to_path_buf(),
            source: std::io::Error::other("injected failure (test seam)"),
        });
    }
    let _ = path;
    Ok(())
}

/// Write the locked document back to the manifest.
fn store_manifest(locked: &mut Locked) -> Result<(), AttachmentError> {
    injected(&locked.session_dir.join(MANIFEST_FILE))?;
    locked
        .manifest
        .store_locked(&mut locked.guard, &locked.document)
}

/// Put `prior` back at `target` after a failed manifest write.
fn undo_write(dir: &Path, target: &Path, id: &str, prior: &[u8]) -> Result<(), AttachmentError> {
    injected(target)?;
    write_then_rename(dir, target, id, prior)
}

/// Remove `path`, logging a failure.
fn remove_quietly(path: &Path) {
    if let Err(e) = std::fs::remove_file(path) {
        tracing::warn!(path = %path.display(), error = %e, "attachments: could not remove a revision file");
    }
}
