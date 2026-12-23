//! The per-file decision `seed::deploy` acts on and the launch deploy plans with (#11368).
//!
//! Why: the launch deploy keeps a copy of every file `seed::deploy` is about
//! to replace (#11368 Q1). Planned and applied from one function, the two can
//! never disagree about which files are replaced.
//! What: [`of_live`] classifies a present file's bytes against the shipped
//! bytes and the shipped history.
//! Test: `a_refresh_updates_an_unedited_earlier_copy`,
//! `an_edited_file_is_never_backed_up_or_overwritten_11368`.

use std::collections::BTreeMap;

use super::ShippedBefore;
use super::refresh;

/// What the launch deploy planned, for the write that follows it (#12406).
pub(crate) struct Guard<'a> {
    /// Whether an edited `scripts/` file is replaced (`--replace-edited`).
    pub(crate) replace_edited: bool,
    /// The sha256 of the bytes the plan kept, by destination.
    pub(crate) kept: &'a BTreeMap<String, String>,
}

impl Guard<'_> {
    /// Whether `live` at `dest` is not the bytes the plan kept.
    ///
    /// Why: #12406 — the backup holds the bytes read at plan time, so a write
    /// over any other bytes would replace an edit no backup holds.
    /// Test: `a_file_changed_between_plan_and_write_is_left_as_is_12406`.
    pub(crate) fn changed_since(&self, dest: &str, live: &[u8]) -> bool {
        self.kept.get(dest).map(String::as_str) != Some(refresh::sha256_hex(live).as_str())
    }
}

/// What `seed::deploy` does with a present file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Disposition {
    /// The bytes are the shipped bytes; nothing to write.
    Same,
    /// An instance-owned file (#10608); kept as is.
    InstanceKept,
    /// An unedited earlier shipped copy (#10571); replaced.
    Replace,
    /// Someone's edit; kept, the shipped copy goes to `<file>.shipped` (#11245).
    Edited,
    /// #12406: an edited `scripts/` file the owner asked to replace with
    /// `tm architect up --replace-edited`; kept first, then replaced.
    ReplaceEdited,
}

/// Whether an edited file at `dest` may be replaced on request (#12406).
///
/// Why: the Architect allows `--replace-edited` for managed scripts only;
/// `local/`, docs, templates and skills keep every edit.
pub(crate) fn replaceable_edit(dest: &str) -> bool {
    dest.starts_with("scripts/")
}

/// The [`Disposition`] of `live`, the bytes on disk at `dest`.
///
/// #12406: `replace_edited` turns an edited `scripts/` file into
/// [`Disposition::ReplaceEdited`]; the launch deploy's backup plan and
/// `seed::deploy_file` pass the same flag, so they agree on what is replaced.
/// Test: `a_refresh_updates_an_unedited_earlier_copy`,
/// `an_upgrade_keeps_instance_files_and_refreshes_framework_files_10608`,
/// `an_edited_script_is_replaced_with_the_flag_and_restored_12406`,
/// `replace_edited_leaves_local_and_non_script_files_untouched_12406`.
pub(crate) fn of_live(
    dest: &str,
    shipped: &[u8],
    live: &[u8],
    shipped_before: ShippedBefore<'_>,
    replace_edited: bool,
) -> Disposition {
    if live == shipped {
        Disposition::Same
    } else if refresh::instance_owned(dest) {
        Disposition::InstanceKept
    } else if shipped_before(dest, live) {
        Disposition::Replace
    } else if replace_edited && replaceable_edit(dest) {
        // #12406: opt-in only; the caller keeps the bytes before the write.
        Disposition::ReplaceEdited
    } else {
        Disposition::Edited
    }
}
