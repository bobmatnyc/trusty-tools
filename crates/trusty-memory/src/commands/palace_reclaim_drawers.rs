//! The drawer half of `palace reclaim --apply`: export, remove, report (#14285).
//!
//! Why: a drawer's export can be the only copy of its text. Reclaim deleted it
//! on almost any error, and an error can arrive after the drawer is gone.
//! What: [`remove_drawers`] exports a drawer and every part of a split it
//! heads, asks for the removal, and never deletes a complete export. After an
//! error it reads the store back and says `removed`, `still there` or
//! `unknown`. `--purge-trash` removes the exports with their trash dir.
//! #14285: [`super::palace_reclaim::scan`] lists no drawer any more, so
//! `apply` hands this step nothing until a selection exists that can prove a
//! turn is a test fixture.
//! Test: `an_error_after_the_removal_keeps_the_export_and_says_removed`,
//! `a_client_timeout_keeps_the_export_and_says_unknown`,
//! `a_split_head_exports_every_part_before_the_removal` (in
//! `palace_reclaim_apply_tests.rs`).

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use trusty_common::memory_rpc::MemoryProtocolError;
use trusty_common::uds::server::RpcError;

use super::palace_reclaim::{ReclaimClass, ReclaimItem};
use super::palace_reclaim_trash::{EntryStatus, TrashEntry};
use super::store_snapshot::with_store_copy;
use crate::engine::palace::Drawer;
use crate::engine::retrieval::chunk_split::{SPLIT_PART, part_id, split_of_tag};

/// No removal was asked for, because no daemon serves the socket.
#[derive(Debug, thiserror::Error)]
#[error(
    "the trusty-memory daemon is not serving; drawers are removed only through its memory.drawer_delete"
)]
pub(crate) struct NotSent;

/// One palace's drawers, read from a private store copy.
struct PalaceRows {
    dir: PathBuf,
    drawers: Vec<Drawer>,
    /// Rows the store holds that could not be decoded.
    unreadable: usize,
}

/// Export each matched fixture drawer into the trash, then remove it through
/// `remove_drawer`.
///
/// Why (#9140 ruling f0): a drawer lives inside `kg.redb`, which the live
/// daemon holds. Removing it through the store API would need the daemon's
/// write lock and would leave its vector, BM25 and KG copies behind; the
/// daemon's own `memory.drawer_delete` removes all of them. The export is
/// what makes the removal recoverable, so it is written first and stays.
/// What: reads each palace's drawers once from a private store copy, then runs
/// [`remove_one`] on each. A palace that cannot be read has nothing removed.
/// Test: `apply_routes_fixture_drawers_through_the_remover_and_exports_them`,
/// `reclaim_apply_removal_is_journaled_via_daemon_forget`.
pub(crate) fn remove_drawers(
    root: &Path,
    matched: &[&ReclaimItem],
    entries: &mut [TrashEntry],
    remove_drawer: &mut dyn FnMut(&str, &str) -> Result<()>,
) {
    let mut by_palace: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (n, item) in matched.iter().enumerate() {
        if item.class == ReclaimClass::FixtureDrawer {
            by_palace
                .entry(item.palace.as_deref().unwrap_or(""))
                .or_default()
                .push(n);
        }
    }
    for (palace, items) in by_palace {
        let dir = root.join(palace);
        let loaded = with_store_copy(&dir, &std::env::temp_dir(), |s| {
            s.load_drawers_with_skipped()
        });
        let (drawers, unreadable) = match loaded {
            Ok(d) => d.unwrap_or_default(),
            Err(e) => {
                let detail = nothing_removed(&e.context("read store copy"));
                for n in items {
                    entries[n].status = EntryStatus::Failed;
                    entries[n].detail = Some(detail.clone());
                }
                continue;
            }
        };
        let rows = PalaceRows {
            dir,
            drawers,
            unreadable,
        };
        for n in items {
            let id = matched[n].drawer_id.as_deref().unwrap_or_default();
            let mut remove = || remove_drawer(palace, id);
            let (status, detail) = remove_one(&rows, id, &entries[n].trash_path, &mut remove);
            entries[n].status = status;
            entries[n].detail = detail;
        }
    }
}

/// The detail of an item for which no removal was asked for.
fn nothing_removed(e: &anyhow::Error) -> String {
    format!("nothing was removed by this run: {e:#}")
}

/// Export one drawer with its split parts to `export`, then call `remove`.
///
/// Why (#14285): an error from `remove` does not say that the drawer is still
/// there, so no error deletes the export or is reported as "left in place".
/// What: an incomplete export stops before `remove`. An error of `remove` is
/// `Failed` with what [`known_state`] reads back; [`removal_audit_lost`] is a
/// removal (#13235). Every detail names the export.
/// Test: see the module doc; `reclaim_with_a_blocked_journal_removes_nothing`.
fn remove_one(
    rows: &PalaceRows,
    id: &str,
    export: &Path,
    remove: &mut dyn FnMut() -> Result<()>,
) -> (EntryStatus, Option<String>) {
    let family = match family_of(rows, id) {
        Ok(Some(family)) => family,
        Ok(None) => {
            let why = "drawer no longer in the store";
            return (EntryStatus::Skipped, Some(why.into()));
        }
        Err(e) => return (EntryStatus::Failed, Some(nothing_removed(&e))),
    };
    if let Err(e) = export_family(export, &family) {
        return (EntryStatus::Failed, Some(nothing_removed(&e)));
    }
    let parts = family.len() - 1;
    let kept = match parts {
        0 => format!("the export is {}", export.display()),
        _ => format!(
            "the export is {}, with {parts} split part(s) beside it",
            export.display()
        ),
    };
    let Err(e) = remove() else {
        let note = (parts > 0).then(|| format!("removed: {kept}"));
        return (EntryStatus::DrawerRemoved, note);
    };
    // #13235: removed, record lost; the export is the only copy.
    if removal_audit_lost(&e) {
        let note = format!("removed: its audit record was lost; {kept}; error: {e:#}");
        return (EntryStatus::DrawerRemoved, Some(note));
    }
    let state = known_state(&rows.dir, &family, &e);
    let detail = format!("{state}; {kept}; error: {e:#}");
    (EntryStatus::Failed, Some(detail))
}

/// The drawer `id` and every part of a split it heads, the head first.
///
/// Why (#14285): the daemon removes the parts with the head, so all of them
/// must be read before the removal.
/// What: `Ok(None)` when the store has no such drawer. An error when a row of
/// the palace cannot be decoded, because it can be a part, or when a part
/// that the `split-part:k/N` tags count is absent.
/// Test: `a_split_with_an_unreadable_part_removes_nothing`.
fn family_of<'a>(rows: &'a PalaceRows, id: &str) -> Result<Option<Vec<&'a Drawer>>> {
    if rows.unreadable > 0 {
        bail!(
            "{} drawer row(s) of this palace cannot be read, and one can be a part of this memory",
            rows.unreadable
        );
    }
    let Some(head) = rows.drawers.iter().find(|d| d.id.to_string() == id) else {
        return Ok(None);
    };
    let tag = split_of_tag(head.id);
    let mut family = vec![head];
    family.extend(
        rows.drawers
            .iter()
            .filter(|d| d.id != head.id && d.tags.contains(&tag)),
    );
    let mut count = 1;
    for d in family.iter().filter(|d| d.tags.contains(&tag)) {
        for place in d.tags.iter().filter_map(|t| t.strip_prefix(SPLIT_PART)) {
            let n: usize = place
                .split_once('/')
                .and_then(|(_, n)| n.parse().ok())
                .with_context(|| format!("split tag {place:?} of drawer {} is damaged", d.id))?;
            count = count.max(n);
        }
    }
    let absent = |k: &usize| {
        let part = part_id(head.id, *k);
        family.iter().all(|d| d.id != part)
    };
    if let Some(k) = (2..=count).find(absent) {
        bail!("part {k} of {count} of this split memory is not in the store");
    }
    Ok(Some(family))
}

/// Write the head to `export` and each part to `<part id>.json` beside it.
fn export_family(export: &Path, family: &[&Drawer]) -> Result<()> {
    for (n, drawer) in family.iter().enumerate() {
        let path = match n {
            0 => export.to_path_buf(),
            _ => export.with_file_name(format!("{}.json", drawer.id)),
        };
        write_export(&path, drawer)?;
    }
    Ok(())
}

/// What is known of `family` after its removal answered with `e`.
///
/// Why (#14285): the daemon can finish a removal after the client gave up, so
/// a drawer that is present after a timeout or a lost connection can be gone
/// later. "Still there" is said only when the call has ended.
/// What: reads the store back from a private copy. The text starts with
/// `removed:`, `still there:`, `partly removed:` or `unknown:`; a store that
/// cannot be read back in full is `unknown`.
/// Test: `an_error_after_the_removal_keeps_the_export_and_says_removed`,
/// `a_client_timeout_keeps_the_export_and_says_unknown`,
/// `a_removal_that_was_not_sent_says_still_there`.
fn known_state(dir: &Path, family: &[&Drawer], e: &anyhow::Error) -> String {
    // An answer ends the call; the other two are raised before it is sent.
    let ended = e
        .chain()
        .any(|c| c.is::<RpcError>() || c.is::<NotSent>() || c.is::<MemoryProtocolError>());
    let read = with_store_copy(dir, &std::env::temp_dir(), |s| {
        s.load_drawers_with_skipped()
    });
    let now = match read {
        Ok(Some((now, 0))) => now,
        Ok(Some((_, n))) => return format!("unknown: {n} drawer row(s) cannot be read back"),
        Ok(None) => return "unknown: the palace store is absent".into(),
        Err(e) => return format!("unknown: the store could not be read back ({e:#})"),
    };
    let total = family.len();
    let left = family
        .iter()
        .filter(|d| now.iter().any(|x| x.id == d.id))
        .count();
    if left == 0 {
        "removed: the store no longer holds it".into()
    } else if !ended {
        format!(
            "unknown: the daemon did not answer and can still remove it; \
             the store now holds {left} of {total} drawer(s)"
        )
    } else if left == total {
        "still there: the store still holds it".into()
    } else {
        format!("partly removed: the store still holds {left} of {total} drawers")
    }
}

/// Whether `e` is the daemon's "removed, audit record lost" answer (#13235).
///
/// Why: that answer states the outcome, so it is reported as a removal.
/// What: true when the chain carries a wire [`RpcError`] with code
/// [`crate::transport::CODE_UNAUDITED_REMOVAL`].
/// Test: `reclaim_keeps_the_export_when_the_removal_audit_record_is_lost`,
/// `call_at_keeps_the_unaudited_removal_code_where_reclaim_finds_it`.
pub(crate) fn removal_audit_lost(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        c.downcast_ref::<RpcError>()
            .is_some_and(|r| r.code == crate::transport::CODE_UNAUDITED_REMOVAL)
    })
}

/// Write one drawer's JSON export, never replacing an earlier one.
///
/// What (#14285): exports now stay after an error, so a second run meets them.
/// An earlier export with this drawer's id and text is used as it is; any
/// other one is an error. A write that fails removes its own partial file: no
/// removal has been asked for at that point.
/// Test: `reclaim_with_a_blocked_journal_removes_nothing`.
fn write_export(path: &Path, drawer: &Drawer) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    let bytes = serde_json::to_vec_pretty(drawer)?;
    let mut f = match std::fs::File::options()
        .write(true)
        .create_new(true)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            return check_earlier_export(path, drawer);
        }
        Err(e) => {
            return Err(e).with_context(|| format!("create drawer export {}", path.display()));
        }
    };
    if let Err(e) = f.write_all(&bytes).and_then(|()| f.sync_all()) {
        let _ = std::fs::remove_file(path);
        return Err(e).with_context(|| format!("write drawer export {}", path.display()));
    }
    Ok(())
}

/// `Ok` when the export already at `path` holds `drawer`'s id and text.
fn check_earlier_export(path: &Path, drawer: &Drawer) -> Result<()> {
    let bytes = std::fs::read(path)
        .with_context(|| format!("read the earlier drawer export {}", path.display()))?;
    let saved: serde_json::Value = serde_json::from_slice(&bytes)
        .with_context(|| format!("parse the earlier drawer export {}", path.display()))?;
    let id = drawer.id.to_string();
    if saved["id"].as_str() != Some(id.as_str())
        || saved["content"].as_str() != Some(drawer.content())
    {
        bail!(
            "an earlier drawer export {} holds other text; refusing to replace it",
            path.display()
        );
    }
    Ok(())
}
