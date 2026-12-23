//! #12795: in-place revision of the assistant's own markdown file — the
//! store half. Every refusal is asserted twice: the call errs, and nothing in
//! the session directory changed.

use std::collections::BTreeMap;
use std::path::Path;

use super::super::revise::FAIL_MANIFEST_AND_UNDO;
use super::super::{
    ASSISTANT_ORIGIN, AttachmentError, AttachmentStore, MAX_MARKDOWN_BYTES, MAX_REVISIONS,
    REVISIONS_DIR,
};
use super::fixture;

const SESSION: &str = "thr_0123456789abcdef";
const FIRST: &str = "# Note\n\nTuesday.\n";
const SECOND: &str = "# Note\n\nWednesday.\n";

/// Every file under `dir`, recursively, with its bytes; a symlink as a marker.
fn snapshot(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    let Ok(read) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in read {
        let path = entry.unwrap().path();
        let meta = std::fs::symlink_metadata(&path).unwrap();
        let key = path.display().to_string();
        if meta.is_dir() {
            out.extend(snapshot(&path));
        } else if meta.is_file() {
            out.insert(key, std::fs::read(&path).unwrap());
        } else {
            out.insert(key, b"<other>".to_vec());
        }
    }
    out
}

/// A store holding one assistant save of `FIRST` as `note.md`.
fn saved() -> (tempfile::TempDir, AttachmentStore, std::path::PathBuf) {
    let (temp, store) = fixture();
    store.save_markdown(SESSION, Some("note"), FIRST).unwrap();
    let dir = store.root().join(SESSION);
    (temp, store, dir)
}

/// Why: #12795 — the revise rewrites the one file in place, records the prior
/// hash, keeps the prior bytes, and survives a reload.
#[test]
fn a_revise_rewrites_the_same_file_and_keeps_the_prior_bytes() {
    let (_temp, store, dir) = saved();
    let first = store.list(SESSION).unwrap().remove(0);
    assert_eq!(first.origin.as_deref(), Some(ASSISTANT_ORIGIN));

    let row = store
        .revise_markdown(SESSION, "note.md", SECOND, false)
        .unwrap();
    assert_eq!(row.id, first.id);
    assert_eq!(row.stored_path, first.stored_path);
    assert_eq!(std::fs::read_to_string(&row.stored_path).unwrap(), SECOND);
    assert_eq!(row.size, SECOND.len() as u64);
    assert_ne!(row.sha256, first.sha256);
    assert!(row.updated_at.is_some());
    assert_eq!(row.revisions.len(), 1);
    let kept = &row.revisions[0];
    assert_eq!(
        (kept.sha256.as_str(), kept.size),
        (first.sha256.as_str(), first.size)
    );
    assert_eq!(kept.stored, "1.md");
    let kept_path = dir.join(REVISIONS_DIR).join(&first.id).join("1.md");
    assert_eq!(std::fs::read_to_string(kept_path).unwrap(), FIRST);
    // Reload: a fresh store reads the same single row.
    let reloaded = AttachmentStore::new(store.root()).list(SESSION).unwrap();
    assert_eq!(reloaded, vec![row]);
}

/// Why: #12795 — a kept revision is restorable, and the restore keeps the
/// bytes it replaces, so nothing is lost.
#[test]
fn a_kept_revision_is_restored_as_a_new_revision() {
    let (_temp, store, _dir) = saved();
    let first = store.list(SESSION).unwrap().remove(0);
    let revised = store
        .revise_markdown(SESSION, "note.md", SECOND, false)
        .unwrap();

    let restored = store.restore_revision(SESSION, "note.md", "1.md").unwrap();
    assert_eq!(
        std::fs::read_to_string(&restored.stored_path).unwrap(),
        FIRST
    );
    assert_eq!(restored.sha256, first.sha256);
    assert_eq!(restored.id, first.id);
    assert_eq!(restored.revisions.len(), 2);
    assert_eq!(restored.revisions[1].sha256, revised.sha256);
    assert_eq!(restored.revisions[1].stored, "2.md");

    // Restoring the revised bytes back is a round trip.
    let again = store.restore_revision(SESSION, "note.md", "2.md").unwrap();
    assert_eq!(std::fs::read_to_string(&again.stored_path).unwrap(), SECOND);
    // An unknown revision, and a kept file that no longer matches its hash, are refused.
    let missing = store.restore_revision(SESSION, "note.md", "9.md");
    assert!(
        matches!(missing, Err(AttachmentError::NotRevisable { .. })),
        "{missing:?}"
    );
    let kept = again
        .stored_path
        .parent()
        .unwrap()
        .join(REVISIONS_DIR)
        .join(&first.id)
        .join("1.md");
    std::fs::write(&kept, "tampered\n").unwrap();
    let tampered = store.restore_revision(SESSION, "note.md", "1.md");
    assert!(
        matches!(tampered, Err(AttachmentError::TamperedManifest { .. })),
        "{tampered:?}"
    );
    assert_eq!(std::fs::read_to_string(&again.stored_path).unwrap(), SECOND);
}

/// Why: #12795 — at most `MAX_REVISIONS` prior versions are kept per file;
/// the oldest is pruned from the row and from disk.
#[test]
fn at_most_ten_revisions_are_kept_and_the_oldest_is_pruned() {
    let (_temp, store, dir) = saved();
    let id = store.list(SESSION).unwrap()[0].id.clone();
    let mut row = None;
    for n in 1..=MAX_REVISIONS + 2 {
        let body = format!("# Note\n\nVersion {n}.\n");
        row = Some(
            store
                .revise_markdown(SESSION, "note.md", &body, false)
                .unwrap(),
        );
    }
    let row = row.unwrap();
    assert_eq!(MAX_REVISIONS, 10);
    assert_eq!(row.revisions.len(), MAX_REVISIONS);
    let kept: Vec<&str> = row.revisions.iter().map(|r| r.stored.as_str()).collect();
    let want: Vec<String> = (3..=MAX_REVISIONS + 2).map(|n| format!("{n}.md")).collect();
    assert_eq!(kept, want);
    let mut on_disk: Vec<String> = std::fs::read_dir(dir.join(REVISIONS_DIR).join(&id))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    on_disk.sort_by_key(|n| n.trim_end_matches(".md").parse::<u32>().unwrap());
    assert_eq!(on_disk, want);
    // The oldest kept revision is version 2's bytes.
    let oldest = dir.join(REVISIONS_DIR).join(&id).join("3.md");
    assert_eq!(
        std::fs::read_to_string(oldest).unwrap(),
        "# Note\n\nVersion 2.\n"
    );
}

/// Why: #12795 — only a stored name of an assistant-written markdown row of
/// this session can be revised: a path, an upload, a legacy row, an unknown
/// name, another session's file and a symlink at the name are refused, and
/// nothing changes.
#[test]
fn a_revise_refuses_paths_uploads_legacy_rows_and_unknown_names() {
    let (temp, store, dir) = saved();
    store
        .store(SESSION, "upload.md", Some("text/markdown"), b"# Up\n")
        .unwrap();
    store.save_markdown(SESSION, Some("legacy"), FIRST).unwrap();
    store
        .save_markdown("thr_00000000000000ff", Some("other"), FIRST)
        .unwrap();
    // A row written before #12795 has no `origin`.
    let manifest = dir.join("manifest.json");
    let mut doc: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&manifest).unwrap()).unwrap();
    for row in doc["attachments"].as_array_mut().unwrap() {
        if row["stored_name"] == "legacy.md" {
            row.as_object_mut().unwrap().remove("origin");
        }
    }
    std::fs::write(&manifest, doc.to_string()).unwrap();
    // A symlink where an assistant file was.
    store.save_markdown(SESSION, Some("linked"), FIRST).unwrap();
    let outside = temp.path().join("outside.md");
    std::fs::write(&outside, "outside\n").unwrap();
    std::fs::remove_file(dir.join("linked.md")).unwrap();
    std::os::unix::fs::symlink(&outside, dir.join("linked.md")).unwrap();

    let before = snapshot(temp.path());
    for name in [
        "../note.md",
        "/etc/passwd",
        "",
        "upload.md",
        "legacy.md",
        "other.md",
        "nope.md",
    ] {
        let result = store.revise_markdown(SESSION, name, SECOND, true);
        assert!(
            matches!(result, Err(AttachmentError::NotRevisable { .. })),
            "{name}: {result:?}"
        );
        assert_eq!(snapshot(temp.path()), before, "{name}");
    }
    let linked = store.revise_markdown(SESSION, "linked.md", SECOND, true);
    assert!(
        matches!(linked, Err(AttachmentError::SymlinkRefused { .. })),
        "{linked:?}"
    );
    assert_eq!(snapshot(temp.path()), before);
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "outside\n");
    // A session with no manifest gets none created.
    let empty = store.revise_markdown("thr_00000000000000ee", "note.md", SECOND, true);
    assert!(
        matches!(empty, Err(AttachmentError::NotRevisable { .. })),
        "{empty:?}"
    );
    assert!(!store.root().join("thr_00000000000000ee").exists());
}

/// Why: #12795 stale-edit guard — bytes edited on disk are overwritten only
/// when the caller read them first, and the prior hash recorded is the
/// edited bytes' hash, not the stale manifest hash.
#[test]
fn an_edited_file_is_revised_only_after_a_read() {
    let (_temp, store, dir) = saved();
    let path = dir.join("note.md");
    let edited = "# Note\n\nTuesday, edited by the author.\n";
    std::fs::write(&path, edited).unwrap();
    let before = snapshot(&dir);

    let refused = store.revise_markdown(SESSION, "note.md", SECOND, false);
    assert!(
        matches!(refused, Err(AttachmentError::EditedSinceSaved { .. })),
        "{refused:?}"
    );
    assert_eq!(snapshot(&dir), before);

    let row = store
        .revise_markdown(SESSION, "note.md", SECOND, true)
        .unwrap();
    let kept = &row.revisions[0];
    assert_eq!(kept.size, edited.len() as u64);
    assert_eq!(
        kept.sha256,
        super::super::store::hex_digest(edited.as_bytes())
    );
}

/// Why: #12795 pass condition 7 — a failed revise leaves the file and the
/// manifest unchanged: oversize, binary, a corrupt manifest, and a failure
/// writing the kept revision.
#[test]
fn a_failed_revise_leaves_the_file_and_manifest_unchanged() {
    let (_temp, store, dir) = saved();
    let id = store.list(SESSION).unwrap()[0].id.clone();
    let before = snapshot(&dir);
    let oversize = "a ".repeat(MAX_MARKDOWN_BYTES as usize);
    for (content, label) in [(oversize.as_str(), "oversize"), ("\u{0}\u{1}png", "binary")] {
        assert!(
            store
                .revise_markdown(SESSION, "note.md", content, true)
                .is_err(),
            "{label}"
        );
        assert_eq!(snapshot(&dir), before, "{label}");
    }

    // The kept revision cannot be written: its directory is read-only. (An
    // entry at `1.md` no longer fails it: a taken number is skipped.)
    use std::os::unix::fs::PermissionsExt as _;
    let kept_dir = dir.join(REVISIONS_DIR).join(&id);
    std::fs::create_dir_all(&kept_dir).unwrap();
    std::fs::set_permissions(&kept_dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    let result = store.revise_markdown(SESSION, "note.md", SECOND, true);
    std::fs::set_permissions(&kept_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(result.is_err(), "{result:?}");
    assert_eq!(snapshot(&dir), before);
    std::fs::remove_dir_all(dir.join(REVISIONS_DIR)).unwrap();

    let manifest = dir.join("manifest.json");
    std::fs::write(&manifest, "{ not json").unwrap();
    let corrupt = snapshot(&dir);
    let result = store.revise_markdown(SESSION, "note.md", SECOND, true);
    assert!(
        matches!(result, Err(AttachmentError::Manifest { .. })),
        "{result:?}"
    );
    assert_eq!(snapshot(&dir), corrupt);
}

/// Why: #12795 — the new row fields are optional: a manifest written before
/// them loads, and its rows read as legacy (no origin, no revisions).
#[test]
fn an_old_manifest_without_the_new_fields_still_loads() {
    let (_temp, store) = fixture();
    let dir = store.root().join(SESSION);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("old.md"), FIRST).unwrap();
    let old = serde_json::json!({
        "version": 1,
        "session_id": SESSION,
        "attachments": [{
            "id": "0123456789abcdef0123456789abcdef",
            "file_name": "old.md",
            "media_type": "text/markdown",
            "size": FIRST.len(),
            "sha256": super::super::store::hex_digest(FIRST.as_bytes()),
            "stored_name": "old.md",
            "created_at": "2026-12-01T00:00:00Z"
        }]
    });
    std::fs::write(dir.join("manifest.json"), old.to_string()).unwrap();
    let rows = store.list(SESSION).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].origin, None);
    assert!(rows[0].revisions.is_empty() && rows[0].updated_at.is_none());
    // A new save keeps the old row unchanged and adds no field to it.
    store.save_markdown(SESSION, Some("new"), SECOND).unwrap();
    let doc: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(doc["version"], 1);
    assert_eq!(doc["attachments"][0], old["attachments"][0]);
    assert_eq!(doc["attachments"][1]["origin"], ASSISTANT_ORIGIN);
}

/// Why: #12795 review (HIGH) — when the manifest write fails after the rename
/// and putting the prior bytes back fails too (ENOSPC hits both), the kept
/// revision is the only copy of the prior bytes: it stays on disk and the
/// error names where it is.
#[test]
fn a_failed_undo_keeps_the_prior_bytes_and_names_where() {
    let (_temp, store, dir) = saved();
    let id = store.list(SESSION).unwrap()[0].id.clone();
    FAIL_MANIFEST_AND_UNDO.with(|f| f.set(true));
    let result = store.revise_markdown(SESSION, "note.md", SECOND, false);
    FAIL_MANIFEST_AND_UNDO.with(|f| f.set(false));

    let kept = dir.join(REVISIONS_DIR).join(&id).join("1.md");
    let prior = std::fs::read_to_string(&kept);
    assert_eq!(
        prior.ok().as_deref(),
        Some(FIRST),
        "the prior bytes are gone"
    );
    let err = result.expect_err("the manifest write failed");
    assert!(
        err.to_string().contains(&kept.display().to_string()),
        "{err}"
    );
}

/// Why: #12795 review (MEDIUM) — after an `UndoFailed` the manifest does not
/// list the kept file, so the next revise must not pick its number and
/// overwrite the only copy of the prior bytes.
#[test]
fn a_kept_file_left_by_a_failed_undo_is_never_overwritten() {
    let (_temp, store, dir) = saved();
    let id = store.list(SESSION).unwrap()[0].id.clone();
    FAIL_MANIFEST_AND_UNDO.with(|f| f.set(true));
    let failed = store.revise_markdown(SESSION, "note.md", SECOND, false);
    FAIL_MANIFEST_AND_UNDO.with(|f| f.set(false));
    assert!(
        matches!(failed, Err(AttachmentError::UndoFailed { .. })),
        "{failed:?}"
    );

    let row = store
        .revise_markdown(SESSION, "note.md", "# Note\n\nThursday.\n", true)
        .unwrap();
    let kept = dir.join(REVISIONS_DIR).join(&id).join("1.md");
    assert_eq!(std::fs::read_to_string(&kept).unwrap(), FIRST);
    let newest = &row.revisions.last().unwrap().stored;
    assert_ne!(newest, "1.md");
}

/// Point the row's first revision at `stored`, as a hand edit of the manifest.
fn tamper_first_revision(dir: &Path, stored: &str) {
    let manifest = dir.join("manifest.json");
    let mut doc: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&manifest).unwrap()).unwrap();
    doc["attachments"][0]["revisions"][0]["stored"] = stored.into();
    std::fs::write(&manifest, doc.to_string()).unwrap();
}

/// Why: #12795 review (MEDIUM) — `revisions[].stored` comes from an editable
/// manifest; a restore never joins a name that is not `<n>.md` into a path.
#[test]
fn a_restore_refuses_a_revision_name_that_climbs_out() {
    let (_temp, store, dir) = saved();
    store
        .revise_markdown(SESSION, "note.md", SECOND, false)
        .unwrap();
    tamper_first_revision(&dir, "../../x");
    // What the climbing name resolves to holds the recorded bytes.
    std::fs::write(dir.join("x"), FIRST).unwrap();

    let result = store.restore_revision(SESSION, "note.md", "../../x");
    assert!(
        matches!(result, Err(AttachmentError::TamperedManifest { .. })),
        "{result:?}"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("note.md")).unwrap(),
        SECOND
    );
}

/// Why: #12795 review (MEDIUM) — pruning never removes a file a tampered
/// revision name points at outside the row's revisions directory.
#[test]
fn a_prune_skips_a_revision_name_that_climbs_out() {
    let (_temp, store, dir) = saved();
    store
        .revise_markdown(SESSION, "note.md", SECOND, false)
        .unwrap();
    tamper_first_revision(&dir, "../../x");
    let sentinel = dir.join("x");
    std::fs::write(&sentinel, "keep me\n").unwrap();

    for n in 0..MAX_REVISIONS {
        let body = format!("# Note\n\nVersion {n}.\n");
        store
            .revise_markdown(SESSION, "note.md", &body, false)
            .unwrap();
    }
    let row = store.list(SESSION).unwrap().remove(0);
    assert!(row.revisions.iter().all(|r| r.stored != "../../x"));
    assert_eq!(std::fs::read_to_string(&sentinel).unwrap(), "keep me\n");
}
