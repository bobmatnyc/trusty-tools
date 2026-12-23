//! The `replace` half of `save_markdown`: revise a saved file in place.
//!
//! Why: #12795 / #12453 R4 — a correction wrote `<name>.<id>.md` beside the
//! file the assistant saved, and the reply named the copy. The owner allowed
//! the assistant to replace its own file in this conversation.
//! What: [`revise`] checks the name the model gave (one saved name, never a
//! path) and calls [`AttachmentStore::revise_markdown`] with the labelled
//! content; the file must have been read this ask ([`read_this_ask`]) when its
//! bytes no longer match the manifest. [`use_replace`] names the file a plain
//! `content` save would duplicate, so the tool can refuse it and point at
//! `replace`, as `retyped_document` points at `source`.
//! Test: `super::super::tests::revise_saved_tests::a_correction_revises_the_same_file_and_records_the_prior_hash`,
//! `super::super::tests::revise_saved_tests::a_new_save_under_a_read_files_title_is_told_to_use_replace`.

use std::path::Path;

use super::super::live_state::ToolCallRecord;
use super::super::read_saved::{
    READ_SAVED_MARKDOWN_TOOL_NAME, is_saved_name, path_like, stored_name,
};
use super::{SAVE_MARKDOWN_TOOL_NAME, labelled};
use crate::attachments::markdown::file_name_for;
use crate::attachments::{
    ASSISTANT_ORIGIN, Attachment, AttachmentError, AttachmentStore, MARKDOWN_MEDIA_TYPE,
};

/// Whether a successful `read_saved_markdown` call of this ask (the model's
/// or the engine's pre-read) returned the saved file `name`.
/// Test: `super::super::tests::revise_saved_tests::a_revise_of_an_edited_file_needs_a_read_this_ask`.
pub fn read_this_ask(calls: &[ToolCallRecord], name: &str) -> bool {
    let head = format!("Saved file `{name}`,");
    calls
        .iter()
        .any(|c| c.ok && c.name == READ_SAVED_MARKDOWN_TOOL_NAME && c.text.starts_with(&head))
}

/// The assistant-written markdown rows of `session`, oldest first.
fn revisable(store: &AttachmentStore, session: &str) -> Vec<Attachment> {
    let rows = match store.list(session) {
        Ok(rows) => rows,
        Err(e) => {
            // A hint only: the revise itself takes the lock and reports the error.
            tracing::warn!(%session, error = %e, "ask: saved files could not be listed for a revise");
            return Vec::new();
        }
    };
    rows.into_iter()
        .filter(|r| {
            r.media_type == MARKDOWN_MEDIA_TYPE
                && r.origin.as_deref() == Some(ASSISTANT_ORIGIN)
                && is_saved_name(&stored_name(r))
        })
        .collect()
}

/// The sentence listing the files `replace` can name.
fn revisable_list(store: &AttachmentStore, session: &str) -> String {
    let names: Vec<String> = revisable(store, session)
        .iter()
        .map(|r| format!("`{}`", stored_name(r)))
        .collect();
    if names.is_empty() {
        return "No file you saved in this conversation can be revised.".into();
    }
    format!("Files you can revise: {}.", names.join(", "))
}

/// Rewrite the saved file `name` of `session` under `root` with `content`.
///
/// Why: #12795 — see the module doc.
/// What: refuses a path-like name or one `save_markdown` cannot produce,
/// listing the revisable names; labels `content` as assistant-written, as a
/// new save does; passes whether this ask read the file as the store's
/// stale-edit permission. The store refuses uploads, legacy rows, symlinks
/// and unknown names.
/// Test: `super::super::tests::revise_saved_tests::a_correction_revises_the_same_file_and_records_the_prior_hash`,
/// `super::super::tests::revise_saved_tests::a_revise_refuses_a_path_an_upload_a_legacy_row_and_an_unknown_name`,
/// `super::super::tests::revise_saved_tests::a_revise_of_an_edited_file_needs_a_read_this_ask`.
pub fn revise(
    root: &Path,
    session: &str,
    name: &str,
    content: &str,
    calls: &[ToolCallRecord],
) -> Result<Attachment, String> {
    let store = AttachmentStore::new(root);
    let name = name.trim();
    // #12795: `replace` names one saved file, never a path.
    if path_like(name) || !is_saved_name(name) {
        return Err(format!(
            "`replace` takes the name of a file you saved in this conversation, never a path. {}",
            revisable_list(&store, session)
        ));
    }
    let read = read_this_ask(calls, name);
    match store.revise_markdown(session, name, &labelled(content), read) {
        Ok(row) => Ok(row),
        Err(AttachmentError::EditedSinceSaved { .. }) => Err(format!(
            "`{name}` changed since it was saved; the author may have edited it. Call \
             `{READ_SAVED_MARKDOWN_TOOL_NAME}` with name=\"{name}\", keep the author's edits, then \
             call `{SAVE_MARKDOWN_TOOL_NAME}` with replace=\"{name}\" again"
        )),
        Err(e @ AttachmentError::NotRevisable { .. }) => {
            Err(format!("{e}. {}", revisable_list(&store, session)))
        }
        Err(e) => Err(e.to_string()),
    }
}

/// The saved file a `content` save under `title` would duplicate.
///
/// Why: #12795 (plan §5 Q3) — a model that read its saved file and then saved
/// the corrected text under the same title wrote a `<name>.<id>.md` copy.
/// What: `Some(stored name)` when the file name `title` gives equals the
/// declared name of an assistant-written markdown row of `session` that this
/// ask read; `None` otherwise, so a first save or a new title saves as before.
/// Test: `super::super::tests::revise_saved_tests::a_new_save_under_a_read_files_title_is_told_to_use_replace`.
pub fn use_replace(
    root: &Path,
    session: &str,
    title: Option<&str>,
    calls: &[ToolCallRecord],
) -> Option<String> {
    let wanted = file_name_for(title).ok()?;
    let store = AttachmentStore::new(root);
    revisable(&store, session)
        .iter()
        .rev()
        .filter(|r| r.file_name == wanted)
        .map(stored_name)
        .find(|name| read_this_ask(calls, name))
}
