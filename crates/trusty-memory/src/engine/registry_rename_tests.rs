//! Tests for `PalaceRegistry::rename_palace` (#9544).
//!
//! Why: the rename moves a palace directory and rewrites the alias map, so
//! every refusal must leave both untouched and every partial run must either
//! roll back or be finishable by a re-run.
//! What: one test per refusal class, the happy path, `replace_empty`, both
//! resume points, the rolled-back move, the reversed rename, and the waits
//! for closed store files and released redb locks.
//! Test: this file.

use super::*;
use crate::engine::palace::{Drawer, Palace};
use crate::engine::store::chat_sessions::ChatSessionStore;
use std::collections::BTreeMap;
use tempfile::tempdir;

/// A short wait so `Busy` refusals answer quickly.
fn opts() -> RenameOptions<'static> {
    RenameOptions {
        busy_wait: Duration::from_millis(200),
        ..RenameOptions::default()
    }
}

/// Create palace `id` under `root` (its handle is dropped, so it is idle).
fn create(
    reg: &PalaceRegistry,
    root: &Path,
    id: &str,
) -> Arc<crate::engine::retrieval::PalaceHandle> {
    let palace = Palace {
        id: PalaceId::new(id),
        name: id.to_string(),
        description: None,
        created_at: chrono::Utc::now(),
        data_dir: root.join(id),
    };
    reg.create_palace(root, palace).expect("create palace")
}

fn json_id(root: &Path, dir: &str) -> (String, String) {
    let p = PalaceStore::load_palace(&root.join(dir)).expect("load palace.json");
    (p.id.0, p.name)
}

fn aliases(root: &Path) -> BTreeMap<String, String> {
    PalaceAliasStore::load_aliases(root).expect("load aliases")
}

/// Why: the happy path — directory moved, id and name rewritten, the old id
/// and every alias of it reach the renamed palace.
/// Test: itself.
#[test]
fn rename_palace_moves_dir_and_rewrites_palace_json() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let reg = PalaceRegistry::new();
    drop(create(&reg, root, "old-p"));
    PalaceAliasStore::register_alias(root, "older", "old-p").unwrap();

    let out = reg
        .rename_palace(root, "old-p", "new-p", &opts())
        .expect("rename");
    assert_eq!((out.old.as_str(), out.new.as_str()), ("old-p", "new-p"));
    assert!(!out.resumed && out.name_rewritten && out.trashed_target.is_none());
    assert!(!root.join("old-p").exists());
    assert_eq!(json_id(root, "new-p"), ("new-p".into(), "new-p".into()));
    let map = aliases(root);
    assert_eq!(map.get("old-p").map(String::as_str), Some("new-p"));
    assert_eq!(map.get("older").map(String::as_str), Some("new-p"));
    for id in ["old-p", "older", "new-p"] {
        let h = reg.open_palace(root, &PalaceId::new(id)).expect("open");
        assert_eq!(h.id.as_str(), "new-p", "{id} reaches the renamed palace");
    }
}

/// Why: a target with drawers must never be replaced, even with
/// `replace_empty`, and the refusal changes nothing.
/// Test: itself.
#[test]
fn rename_palace_refuses_a_nonempty_target() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let reg = PalaceRegistry::new();
    drop(create(&reg, root, "old-p"));
    let target = create(&reg, root, "new-p");
    target
        .kg
        .upsert_drawer_sync(&Drawer::new(uuid::Uuid::new_v4(), "kept"))
        .unwrap();
    drop(target);

    let replace = RenameOptions {
        replace_empty: true,
        ..opts()
    };
    let err = reg
        .rename_palace(root, "old-p", "new-p", &replace)
        .unwrap_err();
    assert!(
        matches!(
            &err,
            PalaceRenameError::TargetNotEmpty {
                reason: PalaceNotEmpty::Drawers(1),
                ..
            }
        ),
        "{err:?}"
    );
    assert!(err.is_conflict());
    assert_eq!(json_id(root, "old-p").0, "old-p");
    assert_eq!(json_id(root, "new-p").0, "new-p");
    assert!(aliases(root).is_empty());
}

/// Why (#9544): chat history alone makes a target non-empty.
/// Test: itself.
#[test]
fn rename_palace_refuses_a_target_with_chat_sessions() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let reg = PalaceRegistry::new();
    drop(create(&reg, root, "old-p"));
    drop(create(&reg, root, "new-p"));
    let chat = ChatSessionStore::open(&root.join("new-p").join("chat_sessions.redb")).unwrap();
    chat.create_session(None).unwrap();
    drop(chat);

    let replace = RenameOptions {
        replace_empty: true,
        ..opts()
    };
    let err = reg
        .rename_palace(root, "old-p", "new-p", &replace)
        .unwrap_err();
    assert!(
        matches!(
            &err,
            PalaceRenameError::TargetNotEmpty {
                reason: PalaceNotEmpty::ChatSessions(1),
                ..
            }
        ),
        "{err:?}"
    );
    assert!(root.join("old-p").join("palace.json").exists());
}

/// Why: renaming an alias would move nothing it names; refuse and point at
/// the real palace.
/// Test: itself.
#[test]
fn rename_palace_refuses_an_alias_source() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let reg = PalaceRegistry::new();
    drop(create(&reg, root, "target-p"));
    PalaceAliasStore::register_alias(root, "alias-p", "target-p").unwrap();

    let err = reg
        .rename_palace(root, "alias-p", "new-p", &opts())
        .unwrap_err();
    assert!(
        matches!(&err, PalaceRenameError::SourceIsAlias { target, .. } if target == "target-p"),
        "{err:?}"
    );
    assert_eq!(json_id(root, "target-p").0, "target-p");
    assert!(!root.join("new-p").exists());
}

/// Why: a missing source is `NotFound`, distinct from a conflict.
/// Test: itself.
#[test]
fn rename_palace_refuses_a_missing_source() {
    let tmp = tempdir().unwrap();
    let reg = PalaceRegistry::new();
    let err = reg
        .rename_palace(tmp.path(), "ghost", "new-p", &opts())
        .unwrap_err();
    assert!(
        matches!(&err, PalaceRenameError::NotFound(id) if id == "ghost"),
        "{err:?}"
    );
    assert!(!err.is_conflict());
    let bad = reg
        .rename_palace(tmp.path(), "ghost", "Bad_Id", &opts())
        .unwrap_err();
    assert!(
        matches!(bad, PalaceRenameError::InvalidTarget { .. }),
        "{bad:?}"
    );
}

/// Why: an empty target is refused without `replace_empty`, and with it is
/// moved to `<root>/.trash/<new>-replaced-<UTC>/`, never deleted.
/// Test: itself.
#[test]
fn rename_palace_replace_empty_trashes_the_target() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let reg = PalaceRegistry::new();
    drop(create(&reg, root, "old-p"));
    drop(create(&reg, root, "new-p"));

    let err = reg
        .rename_palace(root, "old-p", "new-p", &opts())
        .unwrap_err();
    assert!(
        matches!(err, PalaceRenameError::TargetExists { .. }),
        "{err:?}"
    );
    assert!(aliases(root).is_empty(), "a refusal writes no alias");

    let replace = RenameOptions {
        replace_empty: true,
        ..opts()
    };
    let out = reg
        .rename_palace(root, "old-p", "new-p", &replace)
        .expect("rename");
    let trash = out.trashed_target.expect("target trashed");
    assert_eq!(trash.parent(), Some(root.join(".trash").as_path()));
    let name = trash.file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        name.starts_with("new-p-replaced-") && !name.contains("reclaim"),
        "{name}"
    );
    assert_eq!(
        PalaceStore::load_palace(&trash).unwrap().id.as_str(),
        "new-p",
        "the replaced palace sits in the trash intact"
    );
    assert_eq!(json_id(root, "new-p").0, "new-p");
    assert!(!root.join("old-p").exists());
}

/// Why: a handle another caller holds must not be popped; the rename waits
/// `busy_wait`, then refuses with nothing changed.
/// Test: itself.
#[test]
fn rename_palace_refuses_a_referenced_handle_and_leaves_state_unchanged() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let reg = PalaceRegistry::new();
    let held = create(&reg, root, "old-p");

    let err = reg
        .rename_palace(root, "old-p", "new-p", &opts())
        .unwrap_err();
    assert!(
        matches!(&err, PalaceRenameError::Busy { palace, .. } if palace == "old-p"),
        "{err:?}"
    );
    assert!(
        reg.peek(&PalaceId::new("old-p")).is_some(),
        "the held handle stays cached"
    );
    assert_eq!(json_id(root, "old-p").0, "old-p");
    assert!(!root.join("new-p").exists());
    assert!(aliases(root).is_empty());
    drop(held);
}

/// Why: a crash after the alias write and before the move must be finishable
/// by re-running the same rename.
/// Test: itself.
#[test]
fn rename_palace_resumes_after_alias_written_but_dir_unmoved() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let reg = PalaceRegistry::new();
    drop(create(&reg, root, "old-p"));
    PalaceAliasStore::rename_target(root, "old-p", "new-p").unwrap();

    let out = reg
        .rename_palace(root, "old-p", "new-p", &opts())
        .expect("resume");
    assert!(out.resumed);
    assert!(!root.join("old-p").exists());
    assert_eq!(json_id(root, "new-p"), ("new-p".into(), "new-p".into()));
}

/// Why: a crash after the move and before the `palace.json` rewrite must be
/// finishable by re-running the same rename. #9544: in that state an open of
/// `new-p` caches its handle under the json id `old-p`; the resume must drop
/// it, or `old-p` serves a stale handle and `new-p` opens a second Writer.
/// Test: itself.
#[test]
fn rename_palace_resumes_after_dir_moved_but_id_unwritten() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let reg = PalaceRegistry::new().with_writer_intent();
    drop(create(&reg, root, "old-p"));
    PalaceAliasStore::rename_target(root, "old-p", "new-p").unwrap();
    // Close the create-time handle (it points at the pre-move path).
    reg.remove(&PalaceId::new("old-p"));
    std::fs::rename(root.join("old-p"), root.join("new-p")).unwrap();
    assert_eq!(json_id(root, "new-p").0, "old-p");
    drop(
        reg.open_palace(root, &PalaceId::new("new-p"))
            .expect("open"),
    );
    assert!(
        reg.peek(&PalaceId::new("old-p")).is_some(),
        "cached under old"
    );

    let out = reg
        .rename_palace(root, "old-p", "new-p", &opts())
        .expect("resume");
    assert!(out.resumed && out.name_rewritten);
    assert_eq!(json_id(root, "new-p"), ("new-p".into(), "new-p".into()));
    assert!(
        reg.peek(&PalaceId::new("old-p")).is_none(),
        "stale handle gone"
    );
    let h = reg
        .open_palace(root, &PalaceId::new("new-p"))
        .expect("reopen");
    assert_eq!(h.id.as_str(), "new-p");
    assert!(!h.is_read_only(), "one Writer");
    assert_eq!(reg.len(), 1, "exactly one cached handle");
}

/// Why (#9544): `save_palace` refuses a newer-format palace, so a rename that
/// moved one first would stick half-done. The refusal must change nothing.
/// Test: itself.
#[test]
fn rename_palace_refuses_a_newer_format_source_and_changes_nothing() {
    use crate::engine::store::palace_format::PALACE_FORMAT_SUPPORTED;
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let reg = PalaceRegistry::new();
    drop(create(&reg, root, "old-p"));
    reg.remove(&PalaceId::new("old-p"));
    let json = root.join("old-p").join("palace.json");
    let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(&json).unwrap()).unwrap();
    v["format_version"] = serde_json::json!(PALACE_FORMAT_SUPPORTED + 1);
    std::fs::write(&json, serde_json::to_vec_pretty(&v).unwrap()).unwrap();
    let before = std::fs::read(&json).unwrap();

    let err = reg
        .rename_palace(root, "old-p", "new-p", &opts())
        .unwrap_err();
    assert!(matches!(err, PalaceRenameError::Io { .. }), "{err:?}");
    assert!(format!("{err:#}").contains("FormatTooNew"), "{err}");
    assert!(aliases(root).is_empty(), "no alias written");
    assert!(!root.join("new-p").exists(), "dir not moved");
    assert_eq!(
        std::fs::read(&json).unwrap(),
        before,
        "palace.json unchanged"
    );
}

/// Why: a failed move must restore the replaced target and exactly the alias
/// keys the rename wrote.
/// Test: itself.
#[test]
fn rename_palace_failed_move_rolls_back_alias_keys() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let reg = PalaceRegistry::new();
    drop(create(&reg, root, "old-p"));
    drop(create(&reg, root, "new-p"));
    PalaceAliasStore::register_alias(root, "older", "old-p").unwrap();
    PalaceAliasStore::register_alias(root, "new-p", "elsewhere").unwrap();
    let before = aliases(root);
    let old_dir = root.join("old-p");
    let failing = |from: &Path, to: &Path| {
        if from == old_dir {
            Err(std::io::Error::other("injected move failure"))
        } else {
            std::fs::rename(from, to)
        }
    };
    let replace = RenameOptions {
        replace_empty: true,
        ..opts()
    };

    let err = reg
        .rename_palace_with(root, "old-p", "new-p", &replace, &failing)
        .unwrap_err();
    assert!(matches!(err, PalaceRenameError::Io { .. }), "{err:?}");
    assert!(err.to_string().contains("rolled back"), "{err}");
    assert_eq!(aliases(root), before, "every touched key restored");
    assert_eq!(json_id(root, "old-p").0, "old-p");
    assert_eq!(
        json_id(root, "new-p").0,
        "new-p",
        "the trashed target is restored"
    );
}

/// Why: renaming back (`new` is an alias of `old`) is allowed, and both names
/// resolve to one palace, so the rename must take that palace's open-lock
/// once — taking it twice waits on itself until `Busy`.
/// Test: itself.
#[test]
fn rename_palace_allows_the_reverse_rename() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let reg = PalaceRegistry::new();
    drop(create(&reg, root, "a-p"));
    reg.rename_palace(root, "a-p", "b-p", &opts())
        .expect("first rename");

    let out = reg
        .rename_palace(root, "b-p", "a-p", &opts())
        .expect("reverse rename");
    assert_eq!(out.new.as_str(), "a-p");
    assert_eq!(json_id(root, "a-p"), ("a-p".into(), "a-p".into()));
    assert!(!root.join("b-p").exists());
    let map = aliases(root);
    assert_eq!(map.get("b-p").map(String::as_str), Some("a-p"));
    assert_eq!(map.get("a-p"), None, "no alias is keyed by the live id");
}

/// Why (#9945): a dropped handle's KG writer task keeps `kg.redb` open until
/// a runtime worker polls its abort. A rename that moved the directory first
/// left the next open of the new id on a read-only snapshot — the CI failure
/// of `rename_old_id_reads_and_writes_land_in_new_and_old_dir_not_recreated`.
/// What: holds the runtime's only worker across the rename, so the aborted
/// task cannot drop its store, then requires a writable reopen of the new id.
/// Test: itself.
#[test]
fn rename_palace_waits_for_a_dropped_handle_to_close_its_files() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("runtime");
    let _entered = rt.enter();
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let reg = PalaceRegistry::new();
    drop(create(&reg, root, "busy-src"));
    let (started, worker_held) = std::sync::mpsc::channel();
    rt.spawn(async move {
        started.send(()).expect("signal");
        std::thread::sleep(Duration::from_millis(800));
    });
    worker_held.recv().expect("the worker is held");

    let opts = RenameOptions {
        busy_wait: Duration::from_secs(5),
        ..RenameOptions::default()
    };
    reg.rename_palace(root, "busy-src", "busy-dst", &opts)
        .expect("rename");
    let reopened = reg
        .open_palace(root, &PalaceId::new("busy-dst"))
        .expect("open the renamed palace");
    assert!(
        !reopened.is_read_only(),
        "the renamed palace reopened on a read-only snapshot"
    );
}

/// Why (#9945): with `replace_empty`, `check_target` opens and drops the
/// target, whose KG writer keeps `kg.redb` cached until polled. The source
/// then moves onto that path and the next open of `new` reused the trashed
/// target's store (its drawers, its writes landing in `.trash`).
/// What: holds the runtime's only worker across the rename, then requires the
/// reopened `new` palace to hold the source's drawer and to accept a write.
/// Test: itself.
#[test]
fn rename_palace_replace_empty_waits_for_the_targets_dropped_writer() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("runtime");
    let _entered = rt.enter();
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    // Built through a scratch registry that is dropped and awaited, so the
    // registry under test caches no handle: the rename's first wait finds
    // nothing and cannot absorb the held worker below.
    let drawer = Drawer::new(uuid::Uuid::new_v4(), "from the source");
    let kept = drawer.id;
    {
        let scratch = PalaceRegistry::new();
        let src = create(&scratch, root, "rep-src");
        src.kg.upsert_drawer_sync(&drawer).unwrap();
        drop(src);
        drop(create(&scratch, root, "rep-dst"));
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while ["rep-src", "rep-dst"]
        .iter()
        .any(|id| KgStoreRedb::is_cached(&root.join(id).join("kg.redb")))
    {
        assert!(Instant::now() < deadline, "the scratch stores never closed");
        std::thread::sleep(Duration::from_millis(10));
    }
    let reg = PalaceRegistry::new();
    let (started, worker_held) = std::sync::mpsc::channel();
    rt.spawn(async move {
        started.send(()).expect("signal");
        std::thread::sleep(Duration::from_millis(800));
    });
    worker_held.recv().expect("the worker is held");

    let opts = RenameOptions {
        replace_empty: true,
        busy_wait: Duration::from_secs(5),
        ..RenameOptions::default()
    };
    let outcome = reg
        .rename_palace(root, "rep-src", "rep-dst", &opts)
        .expect("rename");
    let trashed = outcome.trashed_target.expect("the target was trashed");
    let reopened = reg
        .open_palace(root, &PalaceId::new("rep-dst"))
        .expect("open the renamed palace");
    assert!(!reopened.is_read_only(), "reopened on a read-only snapshot");
    let ids: Vec<_> = reopened
        .kg
        .load_drawers()
        .unwrap()
        .into_iter()
        .map(|d| d.id)
        .collect();
    assert_eq!(ids, vec![kept], "served the trashed target's store");
    reopened
        .kg
        .upsert_drawer_sync(&Drawer::new(uuid::Uuid::new_v4(), "written after"))
        .expect("the renamed palace is writable");
    assert!(trashed.starts_with(root.join(".trash")));
}

/// Why (#9945): the redb lock lives in `Database`, which `HnswStore` holds
/// itself; a detached blocking job holding an `Arc<HnswStore>` outlives the
/// dropped handle and its `VectorDbState`. A rename that moved the directory
/// then reopened on a read-only snapshot.
/// What: keeps the store alive after the handle drops; the rename must answer
/// `Busy` with `<src>` in place and `<dst>` absent, and succeed once the store
/// is released.
/// Test: itself.
#[test]
fn rename_palace_refuses_while_a_detached_vector_job_holds_the_database() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let reg = PalaceRegistry::new();
    let handle = create(&reg, root, "vec-src");
    let job_store = handle.vector_store.hnsw_arc_for_test();
    drop(handle);

    let err = reg
        .rename_palace(root, "vec-src", "vec-dst", &opts())
        .unwrap_err();
    assert!(matches!(err, PalaceRenameError::Busy { .. }), "{err:?}");
    assert!(root.join("vec-src").exists(), "the source moved");
    assert!(!root.join("vec-dst").exists(), "the target was created");
    assert!(aliases(root).is_empty(), "an alias was written");

    drop(job_store);
    reg.rename_palace(root, "vec-src", "vec-dst", &opts())
        .expect("rename once the job released the store");
    let reopened = reg
        .open_palace(root, &PalaceId::new("vec-dst"))
        .expect("open the renamed palace");
    assert!(!reopened.is_read_only(), "reopened on a read-only snapshot");
}

/// Build palace `id` through a scratch registry, drop it, and wait until no
/// store in this process tracks its redb files.
fn create_untracked(root: &Path, id: &str) {
    drop(create(&PalaceRegistry::new(), root, id));
    let dir = root.join(id);
    let deadline = Instant::now() + Duration::from_secs(10);
    while KgStoreRedb::is_cached(&dir.join(KG_FILE))
        || vector_db_is_open(&dir.join("index.usearch"))
    {
        assert!(Instant::now() < deadline, "the scratch stores never closed");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Hold a raw redb lock on `path` from another thread until the returned
/// sender fires, is dropped, or `hold` elapses; returns once it is held.
fn hold_redb_lock(
    path: PathBuf,
    hold: Duration,
) -> (std::thread::JoinHandle<()>, std::sync::mpsc::Sender<()>) {
    let (locked, lock_held) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let holder = std::thread::spawn(move || {
        let db = redb::Database::create(&path).expect("hold the redb lock");
        locked.send(()).expect("signal");
        let _ = released.recv_timeout(hold);
        drop(db);
    });
    lock_held.recv().expect("the lock is held");
    (holder, release)
}

/// Why (#10035): the #9945 wait polls in-process strong counts, which reach
/// zero before `redb::Database::drop` releases the OS file lock. A reopen
/// racing that drop outlasted the open retry and got a read-only snapshot.
/// What: a raw `redb::Database` with no cached store holds `<src>/kg.redb`
/// for ~500 ms; the rename must wait for the lock, so the new id reopens
/// writable.
/// Test: itself.
#[test]
fn rename_palace_waits_for_a_held_kg_file_lock() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    create_untracked(root, "lock-src");
    let reg = PalaceRegistry::new();
    // Kept alive (not `_`) so the holder waits out the full hold.
    let (holder, _release) = hold_redb_lock(
        root.join("lock-src").join(KG_FILE),
        Duration::from_millis(500),
    );

    let opts = RenameOptions {
        busy_wait: Duration::from_secs(5),
        ..RenameOptions::default()
    };
    reg.rename_palace(root, "lock-src", "lock-dst", &opts)
        .expect("rename");
    let reopened = reg
        .open_palace(root, &PalaceId::new("lock-dst"))
        .expect("open the renamed palace");
    let read_only = reopened.is_read_only();
    drop(reopened);
    holder.join().expect("the lock holder");
    assert!(
        !read_only,
        "the renamed palace reopened on a read-only snapshot"
    );
}

/// Why (#10035): a file lock that outlasts `busy_wait` must refuse the rename
/// with nothing changed, and the lock probe must never create a file.
/// What: `<src>` has no vector file; a raw redb lock on `<src>/kg.redb`
/// outlasts the wait, so the rename is `Busy` with `<src>`, the aliases and
/// `palace.json` unchanged and no vector file created. Once the lock is
/// released the rename succeeds, still creating no vector file.
/// Test: itself.
#[test]
fn rename_palace_refuses_while_a_kg_file_lock_outlasts_the_wait() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    create_untracked(root, "held-src");
    let vectors = root.join("held-src").join("index.usearch.redb");
    std::fs::remove_file(&vectors).expect("a new palace has a vector file");
    let reg = PalaceRegistry::new();
    let (holder, release) =
        hold_redb_lock(root.join("held-src").join(KG_FILE), Duration::from_secs(30));

    let err = reg
        .rename_palace(root, "held-src", "held-dst", &opts())
        .unwrap_err();
    assert!(matches!(err, PalaceRenameError::Busy { .. }), "{err:?}");
    assert_eq!(
        json_id(root, "held-src"),
        ("held-src".into(), "held-src".into())
    );
    assert!(!root.join("held-dst").exists(), "the target was created");
    assert!(aliases(root).is_empty(), "an alias was written");
    assert!(!vectors.exists(), "the probe created the vector file");

    drop(release);
    holder.join().expect("the lock holder");
    reg.rename_palace(root, "held-src", "held-dst", &opts())
        .expect("rename once the lock is released");
    assert!(
        !root.join("held-dst").join("index.usearch.redb").exists(),
        "the probe created the vector file"
    );
}

/// Why (#14581): the rule lives in the primitive too, before the alias write.
/// Test: itself.
#[test]
fn rename_palace_refuses_a_reserved_target() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let reg = PalaceRegistry::new();
    drop(create(&reg, root, "old-p"));
    for new in trusty_common::palace_reserved::RESERVED_PALACE_IDS {
        let err = reg.rename_palace(root, "old-p", new, &opts()).unwrap_err();
        assert!(
            matches!(&err, PalaceRenameError::InvalidTarget { reason, .. }
                if reason.contains("is reserved")),
            "{err:?}"
        );
        assert!(!root.join(new).exists());
    }
    assert_eq!(json_id(root, "old-p").0, "old-p");
    assert!(aliases(root).is_empty());
}

/// Why (#14581): palaces inside the folder would move along with it and no
/// root would serve them afterwards.
/// Test: itself.
#[test]
fn rename_palace_refuses_a_source_that_holds_palaces() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let reg = PalaceRegistry::new();
    drop(create(&reg, root, "old-p"));
    drop(create(&reg, &root.join("old-p"), "inner"));
    let err = reg
        .rename_palace(root, "old-p", "new-p", &opts())
        .unwrap_err();
    assert!(
        matches!(&err, PalaceRenameError::SourceHoldsPalaces { inside, .. }
            if *inside == ["inner"]),
        "{err:?}"
    );
    assert!(err.is_conflict() && err.to_string().contains("inner"));
    assert!(root.join("old-p/inner/palace.json").exists());
    assert!(!root.join("new-p").exists());
    assert!(aliases(root).is_empty());
}

/// Why (#14581): a source folder that cannot be listed may hold palaces.
/// What: a folder inside whose `palace.json` link points at itself makes the
/// listing fail for every user, root included (a mode bit does not stop root).
/// Test: itself.
#[cfg(unix)]
#[test]
fn rename_palace_refuses_a_source_it_cannot_list() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let reg = PalaceRegistry::new();
    drop(create(&reg, root, "old-p"));
    let looped = root.join("old-p/looped");
    std::fs::create_dir(&looped).unwrap();
    std::os::unix::fs::symlink("palace.json", looped.join("palace.json")).unwrap();
    let err = reg
        .rename_palace(root, "old-p", "new-p", &opts())
        .unwrap_err();
    assert!(matches!(err, PalaceRenameError::Io { .. }), "{err:?}");
    assert!(root.join("old-p/palace.json").exists());
    assert!(!root.join("new-p").exists());
    assert!(aliases(root).is_empty());
}
