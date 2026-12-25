//! Tests for `palace reclaim --apply` and `--purge-trash` (#9140 ruling f0).
//! Every test runs on a tempdir root with an injected home and drawer remover;
//! none resolves the live data dir or dials the live daemon.

use super::*;
use crate::commands::palace_reclaim::tests::{backdate, drawer, seed_palace};
use crate::commands::palace_reclaim_drawers::removal_audit_lost;
use crate::commands::palace_reclaim_trash::{MANIFEST_FILE, TrashManifest, purge_trash};
use crate::engine::palace::Drawer;
use crate::engine::retrieval::chunk_split::{part_id, split_of_tag};
use chrono::NaiveDate;
use trusty_common::uds::server::RpcError;

const DATE: &str = "2026-10-04";

/// A palace root holding one item of every class, plus a home dir outside it.
struct Scene {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    now: i64,
    fixtures: Vec<Drawer>,
}

fn scene(fixture_count: usize) -> Scene {
    let fixtures = (0..fixture_count)
        .map(|_| drawer("User: say hi\n\nAssistant: hello", &["turn"]))
        .collect();
    scene_with(fixtures, Vec::new())
}

/// [`scene`] with chosen fixture drawers, and `others` beside them in `busy`.
fn scene_with(fixtures: Vec<Drawer>, others: Vec<Drawer>) -> Scene {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().join("palaces");
    let home = tmp.path().join("home");
    std::fs::create_dir(&root).expect("root");
    std::fs::create_dir(&home).expect("home");
    let now = chrono::Utc::now().timestamp();

    let empty = seed_palace(&root, "old-empty", &[]);
    std::fs::write(empty.join("index.usearch.redb.v2-incompatible"), b"0123").expect("w");
    backdate(&empty, now, 40);

    let mut drawers = fixtures.clone();
    drawers.extend(others);
    drawers.push(drawer("User: a real question\n\nAssistant: ok", &["turn"]));
    let busy = seed_palace(&root, "busy", &drawers);
    std::fs::write(busy.join("kg.redb.pre-compact.bak"), b"backup").expect("w");

    std::fs::create_dir(root.join("t-orphan")).expect("orphan");
    std::fs::write(root.join("t-orphan/recall.redb"), b"orphan").expect("w");
    std::fs::write(root.join("uds_addr"), "/nonexistent/m1-9140.sock").expect("w");
    std::fs::write(root.join("activity.redb.v2-incompatible"), b"old").expect("w");
    Scene {
        _tmp: tmp,
        root,
        home,
        now,
        fixtures,
    }
}

/// The reviewed list exactly as an operator saves it: the dry run's JSON.
fn review(s: &Scene) -> ReviewedList {
    let report = scan(&s.root, s.now).expect("scan");
    serde_json::from_value(serde_json::to_value(&report).expect("to json")).expect("from json")
}

/// Run [`apply`] with a remover that records each call and answers `answer`.
fn run(
    s: &Scene,
    list: &ReviewedList,
    answer: impl Fn(&str) -> Result<()>,
) -> (Result<ApplyReport>, Vec<(String, String)>) {
    let mut calls = Vec::new();
    let mut remover = |p: &str, id: &str| {
        calls.push((p.to_string(), id.to_string()));
        answer(id)
    };
    let mut env = ApplyEnv {
        home: Some(&s.home),
        now_unix: s.now,
        date: DATE.into(),
        reviewed_path: PathBuf::from("reviewed.json"),
        remove_drawer: &mut remover,
    };
    let report = apply(&s.root, list, &mut env);
    (report, calls)
}

/// The list row for one drawer of `busy`, as an older dry run wrote it.
fn drawer_item(s: &Scene, d: &Drawer) -> ReclaimItem {
    ReclaimItem {
        class: ReclaimClass::FixtureDrawer,
        palace: Some("busy".into()),
        path: s.root.join("busy/kg.redb"),
        bytes: d.content().len() as u64,
        mtime_unix: Some(d.created_at.timestamp()),
        drawer_id: Some(d.id.to_string()),
        reason: "trusty-code e2e fixture turn".into(),
    }
}

/// Run [`remove_drawers`] on the scene's fixture drawers.
///
/// Why (#14285): the scan lists no drawer, so the removal step is driven
/// directly instead of through [`apply`].
fn remove_fixtures(s: &Scene, remover: &mut dyn FnMut(&str, &str) -> Result<()>) -> ApplyReport {
    let trash_dir = prepare_trash_dir(&s.root, DATE).expect("trash dir");
    let items: Vec<ReclaimItem> = s.fixtures.iter().map(|d| drawer_item(s, d)).collect();
    let matched: Vec<&ReclaimItem> = items.iter().collect();
    let mut entries: Vec<TrashEntry> = matched
        .iter()
        .map(|i| pending_entry(i, &s.root, &trash_dir))
        .collect();
    remove_drawers(&s.root, &matched, &mut entries, remover);
    ApplyReport {
        root: s.root.clone(),
        trash_dir,
        entries,
        ..Default::default()
    }
}

/// The production route without the socket: the real `memory.drawer_delete`
/// handler, its error on the wire type.
fn handler_remover(state: &crate::AppState) -> impl FnMut(&str, &str) -> Result<()> {
    let rt = tokio::runtime::Handle::current();
    move |palace: &str, id: &str| -> Result<()> {
        let params = serde_json::from_value(serde_json::json!({
            "palace_id": palace, "drawer_id": id,
        }))?;
        tokio::task::block_in_place(|| {
            rt.block_on(crate::transport::methods::palaces::delete_drawer(
                state, params,
            ))
        })
        .map(|_| ())
        .map_err(|e| anyhow::Error::new(RpcError::from(e)).context("memory.drawer_delete failed"))
    }
}

/// Where the export of `id` belongs.
fn export_of(s: &Scene, id: uuid::Uuid) -> PathBuf {
    trash(s).join(format!("busy/kg.redb.drawers/{id}.json"))
}

/// The one entry of a one-fixture run, with its detail.
fn only_entry(r: &ApplyReport) -> (EntryStatus, String) {
    assert_eq!(r.entries.len(), 1, "{}", r.render_text());
    let e = &r.entries[0];
    (e.status, e.detail.clone().unwrap_or_default())
}

/// Both reports of a kept export: the manifest detail starts with `state`,
/// names the export, and is in the printed text.
fn assert_says(r: &ApplyReport, state: &str, export: &Path) {
    let (_, detail) = only_entry(r);
    assert!(detail.starts_with(state), "want {state:?}: {detail}");
    let export = export.display().to_string();
    assert!(detail.contains(&export), "names no export: {detail}");
    let text = r.render_text();
    assert!(text.contains(&detail), "not printed: {text}");
}

fn status_of(r: &ApplyReport, path: &Path) -> Vec<EntryStatus> {
    r.entries
        .iter()
        .filter(|e| e.original_path == path && e.drawer_id.is_none())
        .map(|e| e.status)
        .collect()
}

fn trash(s: &Scene) -> PathBuf {
    s.root.join(".trash").join(format!("{DATE}-reclaim"))
}

/// Why (#9140 ruling f0, AC 1-2): every reviewed item moves by rename to the
/// dated trash dir at its relative path, a nested item rides with its palace,
/// the manifest records each one, and the trash is not re-listed by the next
/// dry run.
/// Test: itself.
#[test]
fn apply_moves_the_reviewed_items_and_writes_the_manifest() {
    let s = scene(0);
    let list = review(&s);
    let (report, calls) = run(&s, &list, |_| Ok(()));
    let report = report.expect("apply");
    assert_eq!(report.not_applied(), 0, "{}", report.render_text());
    assert!(report.new_since_review.is_empty());
    let t = trash(&s);
    for rel in [
        "old-empty",
        "t-orphan",
        "uds_addr",
        "activity.redb.v2-incompatible",
        "busy/kg.redb.pre-compact.bak",
    ] {
        assert!(!s.root.join(rel).exists(), "{rel} must have moved");
        assert!(t.join(rel).exists(), "{rel} must be in the trash");
    }
    assert!(
        t.join("old-empty/index.usearch.redb.v2-incompatible")
            .is_file()
    );
    assert_eq!(
        status_of(
            &report,
            &s.root.join("old-empty/index.usearch.redb.v2-incompatible")
        ),
        vec![EntryStatus::MovedWithParent]
    );
    assert!(
        s.root.join("busy/kg.redb").is_file(),
        "a listed palace's store stays"
    );
    assert!(calls.is_empty(), "no drawer is removed: {calls:?}");

    let manifest: TrashManifest =
        serde_json::from_slice(&std::fs::read(t.join(MANIFEST_FILE)).expect("manifest"))
            .expect("parse manifest");
    assert_eq!(manifest.entries.len(), list.items.len());
    assert!(
        manifest
            .entries
            .iter()
            .all(|e| e.status != EntryStatus::Pending)
    );
    let after = scan(&s.root, s.now).expect("rescan");
    assert!(
        after
            .items
            .iter()
            .all(|i| !i.path.starts_with(s.root.join(".trash"))),
        "the trash must not be re-listed: {}",
        after.render_text()
    );
}

/// Why (#9140 ruling f0, AC 1): an item that changed or vanished since the
/// review is skipped and reported, and an item that appeared is untouched.
/// Test: itself.
#[test]
fn apply_skips_an_item_that_changed_since_review() {
    let s = scene(0);
    let list = review(&s);
    let bak = s.root.join("busy/kg.redb.pre-compact.bak");
    std::fs::write(&bak, b"backup grew").expect("change");
    std::fs::remove_file(s.root.join("activity.redb.v2-incompatible")).expect("vanish");
    std::fs::create_dir(s.root.join("t-new")).expect("appear");

    let (report, _) = run(&s, &list, |_| Ok(()));
    let report = report.expect("apply");
    assert_eq!(report.unmatched.len(), 2, "{}", report.render_text());
    assert!(report.not_applied() > 0);
    assert_eq!(std::fs::read(&bak).expect("bak stays"), b"backup grew");
    assert!(
        s.root.join("t-new").is_dir(),
        "an unreviewed item is untouched"
    );
    assert!(report.new_since_review.iter().any(|l| l.ends_with("t-new")));
    assert!(
        !s.root.join("t-orphan").exists(),
        "unchanged items still move"
    );
}

/// Why (#9140 ruling f0): the scan-to-move window is closed by a second
/// size/mtime check under the store locks.
/// Test: itself.
#[test]
fn move_one_skips_an_item_changed_after_the_scan() {
    let s = scene(0);
    let list = review(&s);
    let item = list
        .items
        .iter()
        .find(|i| i.class == ReclaimClass::OrphanDir)
        .expect("orphan listed");
    std::fs::write(s.root.join("t-orphan/late.txt"), b"late").expect("change");
    let target = s.root.join("moved-here");
    let outcome = move_one(item, Some(&item.path), &target);
    assert!(matches!(outcome, Err(Outcome::Skip(_))));
    assert!(item.path.is_dir() && !target.exists());
}

/// Why (#9140 ruling f0): a rename onto an existing trash path would replace
/// an earlier trashed file, so an occupied target fails the item.
/// Test: itself.
#[test]
fn move_one_refuses_to_overwrite_an_existing_trash_path() {
    let s = scene(0);
    let list = review(&s);
    let item = list
        .items
        .iter()
        .find(|i| i.class == ReclaimClass::StaleUdsAddr)
        .expect("uds_addr listed");
    let target = s.root.join("occupied");
    std::fs::write(&target, b"earlier").expect("occupy");
    assert!(matches!(
        move_one(item, None, &target),
        Err(Outcome::Fail(_))
    ));
    assert_eq!(std::fs::read(&target).expect("kept"), b"earlier");
    assert!(item.path.is_file());
}

/// Why (#9140 ruling f0, AC 1): a list reviewed for another root names other
/// paths, so the apply refuses it outright.
/// Test: itself.
#[test]
fn apply_refuses_a_list_reviewed_for_another_root() {
    let s = scene(0);
    let mut list = review(&s);
    list.root = s.home.clone();
    let (report, _) = run(&s, &list, |_| Ok(()));
    assert!(report.is_err());
    assert!(!s.root.join(".trash").exists());
}

/// Why (#9140 ruling f0, AC 2): a `.trash` that is a symlink would put the
/// trash, and the moves, outside the root; the apply refuses it.
/// Test: itself.
#[cfg(unix)]
#[test]
fn apply_refuses_a_symlinked_trash_dir() {
    let s = scene(0);
    let list = review(&s);
    let elsewhere = s.home.join("elsewhere");
    std::fs::create_dir(&elsewhere).expect("elsewhere");
    std::os::unix::fs::symlink(&elsewhere, s.root.join(".trash")).expect("link");
    let (report, _) = run(&s, &list, |_| Ok(()));
    assert!(report.is_err());
    assert!(s.root.join("t-orphan").is_dir());
    assert_eq!(std::fs::read_dir(&elsewhere).expect("ls").count(), 0);
}

/// Why (#9140 ruling f0, AC 3): a palace whose redb store the live daemon
/// holds open is never moved, nor is anything inside it.
/// Test: itself.
#[test]
fn apply_skips_a_palace_whose_store_is_locked() {
    let s = scene(0);
    let list = review(&s);
    let store = s.root.join("old-empty/kg.redb");
    assert!(store.is_file(), "the seeded palace has a store to hold");
    let held = redb::Database::open(&store).expect("hold the store as the daemon does");

    let (report, _) = run(&s, &list, |_| Ok(()));
    let report = report.expect("apply");
    drop(held);
    let empty = s.root.join("old-empty");
    assert!(
        empty.join("kg.redb").is_file(),
        "a held palace stays in place"
    );
    let st = status_of(&report, &empty);
    assert_eq!(st, vec![EntryStatus::Skipped], "{}", report.render_text());
    let why = report
        .entries
        .iter()
        .find(|e| e.original_path == empty)
        .and_then(|e| e.detail.clone())
        .unwrap_or_default();
    assert!(why.contains("held open by the live daemon"), "{why}");
    assert_eq!(
        status_of(&report, &empty.join("index.usearch.redb.v2-incompatible")),
        vec![EntryStatus::Skipped]
    );
    assert!(report.not_applied() >= 2);
}

/// Why (#9140 ruling f0, AC 3): the root must never be `/`, home, or an
/// ancestor of home; an unknown home refuses too.
/// Test: itself.
#[test]
fn reclaim_root_check_refuses_root_home_and_its_ancestors() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let data = home.join("data");
    std::fs::create_dir_all(&data).expect("dirs");
    for (root, home_arg) in [
        (Path::new("/"), Some(home.as_path())),
        (home.as_path(), Some(home.as_path())),
        (tmp.path(), Some(home.as_path())),
        (Path::new("relative/root"), Some(home.as_path())),
        (data.as_path(), None),
    ] {
        assert!(
            check_root(root, home_arg).is_err(),
            "{} must be refused",
            root.display()
        );
    }
    check_root(&data, Some(&home)).expect("a dir inside home is a valid root");
}

/// Why (#9140 ruling f0, AC 3): a bad root stops the apply before it scans,
/// creates a trash dir, or moves anything.
/// Test: itself.
#[test]
fn apply_refuses_a_bad_root_before_touching_anything() {
    let mut s = scene(0);
    let list = review(&s);
    s.home = s.root.join("inside-home-check");
    std::fs::create_dir(&s.home).expect("home under root");
    let (report, calls) = run(&s, &list, |_| Ok(()));
    let err = report.expect_err("an ancestor of home is refused");
    assert!(err.to_string().contains("ancestor"), "{err:#}");
    assert!(calls.is_empty());
    assert!(!s.root.join(".trash").exists(), "no trash dir is made");
    assert!(s.root.join("t-orphan").is_dir() && s.root.join("uds_addr").is_file());
}

/// Why (#9140 ruling f0, AC 3): a failed rename leaves that item in place,
/// records it failed, and the run carries on; nothing is copied or deleted.
/// Test: itself.
#[cfg(unix)]
#[test]
fn apply_continues_past_a_rename_failure_and_deletes_nothing() {
    use std::os::unix::fs::PermissionsExt as _;
    let s = scene(0);
    let list = review(&s);
    let busy = s.root.join("busy");
    std::fs::set_permissions(&busy, std::fs::Permissions::from_mode(0o555)).expect("chmod");
    let (report, _) = run(&s, &list, |_| Ok(()));
    std::fs::set_permissions(&busy, std::fs::Permissions::from_mode(0o755)).expect("chmod back");
    let report = report.expect("apply");
    let bak = busy.join("kg.redb.pre-compact.bak");
    assert_eq!(status_of(&report, &bak), vec![EntryStatus::Failed]);
    assert_eq!(std::fs::read(&bak).expect("bak stays"), b"backup");
    assert!(!trash(&s).join("busy/kg.redb.pre-compact.bak").exists());
    assert!(!s.root.join("uds_addr").exists(), "later items still move");
    assert_eq!(report.not_applied(), 1, "{}", report.render_text());
}

/// Why (#9140 ruling f0): a drawer is exported to the trash before the daemon
/// removes it. #14285: an error leaves the export where it is.
/// Test: itself.
#[test]
fn apply_routes_fixture_drawers_through_the_remover_and_exports_them() {
    let s = scene(2);
    let refused = s.fixtures[1].id.to_string();
    let mut calls = 0;
    let mut remover = |_: &str, id: &str| -> Result<()> {
        calls += 1;
        if id == refused {
            bail!("connection lost");
        }
        Ok(())
    };
    let report = remove_fixtures(&s, &mut remover);
    assert_eq!(calls, 2);
    for f in &s.fixtures {
        let body = std::fs::read_to_string(export_of(&s, f.id)).expect("export stays");
        assert!(body.contains("say hi"), "{body}");
    }
    let failed: Vec<_> = report
        .entries
        .iter()
        .filter(|e| e.status == EntryStatus::Failed)
        .filter_map(|e| e.drawer_id.clone())
        .collect();
    assert_eq!(failed, vec![refused]);
}

/// Why (#14285): a saved list from an older version names turns by their
/// prompt, and one of them can be a user's own turn.
/// What: a list holding such a row is applied. The remover is not called, the
/// drawer stays, and the row is reported as not acted on.
/// Test: itself.
#[test]
fn an_older_reviewed_list_does_not_remove_a_turn() {
    let s = scene(1);
    let mut list = review(&s);
    list.items = vec![drawer_item(&s, &s.fixtures[0])];
    let (report, calls) = run(&s, &list, |_| Ok(()));
    let report = report.expect("apply");
    assert!(calls.is_empty(), "a turn was removed: {calls:?}");
    assert!(report.entries.is_empty(), "{}", report.render_text());
    assert_eq!(report.unmatched.len(), 1, "{}", report.render_text());
    assert_eq!(report.not_applied(), 1);
}

/// A dated trash dir under `base` with an optional manifest.
fn trash_dir(base: &Path, name: &str, manifest: bool) -> PathBuf {
    let d = base.join(name);
    std::fs::create_dir_all(&d).expect("mkdir");
    std::fs::write(d.join("item"), b"x").expect("item");
    if manifest {
        std::fs::write(d.join(MANIFEST_FILE), b"{}").expect("manifest");
    }
    d
}

/// Why (#9140 ruling f0, AC 4): the purge removes only real, dated,
/// manifest-bearing dirs under `.trash` older than 7 days, and never follows
/// a symlink out of the trash.
/// Test: itself.
#[cfg(unix)]
#[test]
fn purge_removes_only_old_dated_trash_dirs_with_a_manifest() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().join("palaces");
    let base = root.join(".trash");
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&outside).expect("outside");
    std::fs::write(outside.join("precious"), b"keep").expect("precious");
    let today = NaiveDate::from_ymd_opt(2026, 10, 4).expect("date");

    let old = trash_dir(&base, "2026-09-01-reclaim", true);
    symlink(outside.join("precious"), old.join("link")).expect("link");
    let edge_gone = trash_dir(&base, "2026-09-26-reclaim", true);
    let edge_kept = trash_dir(&base, "2026-09-27-reclaim", true);
    let recent = trash_dir(&base, "2026-10-01-reclaim", true);
    let no_manifest = trash_dir(&base, "2026-09-02-reclaim", false);
    let undated = trash_dir(&base, "old-stuff", true);
    let suffixed = trash_dir(&base, "2026-09-01-reclaim-x", true);
    let outside_dated = trash_dir(&outside, "2026-09-03-reclaim", true);
    symlink(&outside_dated, base.join("2026-09-03-reclaim")).expect("dir link");
    let non_trash = trash_dir(&root, "2026-09-01-reclaim", true);
    let link_manifest = trash_dir(&base, "2026-09-05-reclaim", false);
    symlink(outside.join("precious"), link_manifest.join(MANIFEST_FILE)).expect("mlink");

    let report = purge_trash(&root, today).expect("purge");
    assert_eq!(report.removed, vec![old.clone(), edge_gone.clone()]);
    assert!(report.failed.is_empty());
    for kept in [
        &edge_kept,
        &recent,
        &no_manifest,
        &undated,
        &suffixed,
        &link_manifest,
    ] {
        assert!(kept.is_dir(), "{} must be kept", kept.display());
    }
    assert!(base.join("2026-09-03-reclaim").symlink_metadata().is_ok());
    assert!(outside_dated.join(MANIFEST_FILE).is_file());
    assert!(
        non_trash.join(MANIFEST_FILE).is_file(),
        "a path outside .trash"
    );
    assert_eq!(
        std::fs::read(outside.join("precious")).expect("target"),
        b"keep"
    );
}

/// Why (#9140 ruling f0, AC 4): a `.trash` that is a symlink is refused, so
/// the purge can never reach a directory outside the root.
/// Test: itself.
#[cfg(unix)]
#[test]
fn purge_refuses_a_symlinked_trash_base() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().join("palaces");
    std::fs::create_dir(&root).expect("root");
    let outside = tmp.path().join("elsewhere");
    let victim = trash_dir(&outside, "2020-01-01-reclaim", true);
    std::os::unix::fs::symlink(&outside, root.join(".trash")).expect("link");
    let today = NaiveDate::from_ymd_opt(2026, 10, 4).expect("date");
    assert!(purge_trash(&root, today).is_err());
    assert!(victim.join(MANIFEST_FILE).is_file());
}

/// Why (#9283 design §2): `reclaim --apply` removes fixture drawers through the
/// daemon's `memory.drawer_delete`, which wrote no journal line, so the
/// cleanup would read as an unexplained drawer-count drop.
/// What: the `remove_drawer` seam calls the real `memory.drawer_delete`
/// handler on an in-process daemon state over the scene's root; every removed
/// fixture leaves a `user_forget` record with no content copy.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reclaim_apply_removal_is_journaled_via_daemon_forget() {
    use crate::engine::maintenance_log::read_journal;
    crate::engine::retrieval::seed_shared_embedder_with_mock();
    let s = scene(2);
    let state = crate::AppState::new(s.root.clone());
    state.set_ready();
    let report = remove_fixtures(&s, &mut handler_remover(&state));
    assert_eq!(report.not_applied(), 0, "{}", report.render_text());

    let records = read_journal(&s.root.join("busy")).expect("journal").records;
    for f in &s.fixtures {
        let rec = records
            .iter()
            .find(|r| r.drawer_id == f.id)
            .unwrap_or_else(|| panic!("no journal record for {}: {records:?}", f.id));
        // Compared by its journal name so this test also compiles before the fix.
        assert_eq!(
            serde_json::to_value(rec.reason).expect("reason"),
            "user_forget"
        );
        assert!(rec.drawer.is_none(), "a reclaim removal keeps no copy");
    }
}

/// Why (#14232): a journal that refuses the record stops the removal, so the
/// drawer is still in the palace and reclaim must not report it removed.
/// #14285: the export stays on any error, and a later run can use it.
/// What: blocks the `busy` palace's journal with a directory, then removes
/// through the real `memory.drawer_delete` handler. The drawer stays and its
/// entry says so. With the journal repaired, a second run removes it.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reclaim_with_a_blocked_journal_removes_nothing() {
    use crate::engine::maintenance_log::journal_path;
    crate::engine::retrieval::seed_shared_embedder_with_mock();
    let s = scene(1);
    let blocked = journal_path(&s.root.join("busy"));
    std::fs::create_dir_all(&blocked).expect("block the journal");
    let state = crate::AppState::new(s.root.clone());
    state.set_ready();
    let mut remover = handler_remover(&state);
    let report = remove_fixtures(&s, &mut remover);

    let fixture = s.fixtures[0].id;
    let export = export_of(&s, fixture);
    let busy = crate::engine::palace::PalaceId::new("busy");
    let handle = state.registry.open_palace(&state.data_root, &busy);
    let handle = handle.expect("open busy");
    let present = || handle.drawers.read().iter().any(|d| d.id == fixture);
    assert!(present(), "the drawer must stay: {}", report.render_text());
    let (status, detail) = only_entry(&report);
    assert_eq!(status, EntryStatus::Failed, "{detail}");
    assert!(detail.contains("nothing was removed"), "{detail}");
    assert!(export.is_file(), "the export stays: {detail}");
    assert_says(&report, "still there:", &export);

    std::fs::remove_dir(&blocked).expect("repair the journal");
    let report = remove_fixtures(&s, &mut remover);
    let (status, detail) = only_entry(&report);
    assert_eq!(status, EntryStatus::DrawerRemoved, "{detail}");
    assert!(!present(), "the second run removes it");
    assert!(export.is_file());
}

/// Why (#14285): an error can arrive after the removal. The export is then the
/// only copy, and reclaim deleted it and called the drawer left in place.
/// What: blocks the palace's L1 snapshot file, so the real handler removes the
/// drawer and then fails on the snapshot save. The export must stay, and the
/// entry must say the drawer is removed.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_error_after_the_removal_keeps_the_export_and_says_removed() {
    crate::engine::retrieval::seed_shared_embedder_with_mock();
    let s = scene(1);
    let state = crate::AppState::new(s.root.clone());
    state.set_ready();
    let busy = crate::engine::palace::PalaceId::new("busy");
    let handle = state.registry.open_palace(&state.data_root, &busy);
    let handle = handle.expect("open busy");
    let snapshot = s.root.join("busy/l1_cache.json");
    let _ = std::fs::remove_file(&snapshot);
    std::fs::create_dir_all(snapshot.join("occupied")).expect("block the snapshot");

    let report = remove_fixtures(&s, &mut handler_remover(&state));

    let fixture = s.fixtures[0].id;
    let (status, detail) = only_entry(&report);
    assert!(
        handle.drawers.read().iter().all(|d| d.id != fixture),
        "the scene must remove the drawer: {detail}"
    );
    assert!(
        detail.contains("L1 snapshot"),
        "the scene's error: {detail}"
    );
    let export = export_of(&s, fixture);
    assert!(export.is_file(), "the only copy is gone: {detail}");
    assert_eq!(status, EntryStatus::Failed, "the error stays an error");
    assert_says(&report, "removed:", &export);
}

/// Why (#14285): the daemon can finish a removal after the client gave up, so
/// a drawer that still reads as present after a timeout can be gone later.
/// What: a fake daemon that does not answer, called through the real
/// `client::call_at` with a short budget. The export must stay and the entry
/// must say the outcome is unknown.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_timeout_keeps_the_export_and_says_unknown() {
    use trusty_common::uds::server::{RpcRouter, RpcServeOptions, serve_until};
    let s = scene(1);
    let router = RpcRouter::new().typed::<serde_json::Value, serde_json::Value, _, _>(
        "memory.drawer_delete",
        |_| async {
            tokio::time::sleep(Duration::from_secs(60)).await;
            Ok(serde_json::json!({ "deleted": true }))
        },
    );
    let dir = tempfile::tempdir().expect("tempdir");
    let socket = dir.path().join("fake-memory.sock");
    let listener = trusty_common::uds::bind_hardened(&socket).expect("bind");
    let server = tokio::spawn(async move {
        let options = RpcServeOptions::default();
        serve_until(
            &listener,
            std::sync::Arc::new(router),
            options,
            std::future::pending::<()>(),
        )
        .await;
    });
    let rt = tokio::runtime::Handle::current();
    let mut remover = |palace: &str, id: &str| -> Result<()> {
        let params = serde_json::json!({ "palace_id": palace, "drawer_id": id });
        let budget = Duration::from_secs(2);
        tokio::task::block_in_place(|| {
            rt.block_on(crate::client::call_at(
                &socket,
                "memory.drawer_delete",
                params,
                budget,
            ))
        })
        .map(|_| ())
    };
    let report = remove_fixtures(&s, &mut remover);
    server.abort();

    let (status, detail) = only_entry(&report);
    let export = export_of(&s, s.fixtures[0].id);
    assert!(export.is_file(), "the outcome is not known: {detail}");
    assert_eq!(status, EntryStatus::Failed, "{detail}");
    assert_says(&report, "unknown:", &export);
}

/// Why (#14285): a removal that never reached the daemon cannot finish later,
/// so its drawer is still there and "unknown" would be wrong.
/// What: the two errors raised before the request is sent.
/// Test: itself.
#[test]
fn a_removal_that_was_not_sent_says_still_there() {
    use trusty_common::memory_rpc::MemoryProtocolError;
    for not_serving in [true, false] {
        let s = scene(1);
        let mut remover = |_: &str, _: &str| -> Result<()> {
            if not_serving {
                return Err(NotSent.into());
            }
            Err(MemoryProtocolError::HandshakeFailed {
                socket: PathBuf::from("fake.sock"),
                cause: "timed out".into(),
            }
            .into())
        };
        let report = remove_fixtures(&s, &mut remover);
        let export = export_of(&s, s.fixtures[0].id);
        assert!(export.is_file());
        assert_eq!(only_entry(&report).0, EntryStatus::Failed);
        assert_says(&report, "still there:", &export);
    }
}

/// Parts 2..=`n` of a split headed by `head`, with the tags the split writes.
fn split_tails(head: &mut Drawer, n: usize) -> Vec<Drawer> {
    let of = split_of_tag(head.id);
    head.tags.push(of.clone());
    head.tags.push(format!("split-part:1/{n}"));
    (2..=n)
        .map(|k| {
            let mut d = drawer(&format!("text of part {k}"), &["turn"]);
            d.id = part_id(head.id, k);
            d.tags.push(of.clone());
            d.tags.push(format!("split-part:{k}/{n}"));
            d
        })
        .collect()
}

/// Every export file's text, joined.
fn exported_text(s: &Scene) -> String {
    std::fs::read_dir(trash(s).join("busy/kg.redb.drawers"))
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| std::fs::read_to_string(e.path()).ok())
                .collect()
        })
        .unwrap_or_default()
}

/// Why (#14285): the daemon removes every part of a split with its head, and
/// reclaim exported the head alone, so the other parts' text was lost.
/// What: at the moment the removal is asked for, the exports must already hold
/// the text of all three parts.
/// Test: itself.
#[test]
fn a_split_head_exports_every_part_before_the_removal() {
    let mut head = drawer("User: say hi\n\nAssistant: head text", &["turn"]);
    let tails = split_tails(&mut head, 3);
    let s = scene_with(vec![head], tails.clone());
    let mut at_removal = Vec::new();
    let mut remover = |_: &str, _: &str| -> Result<()> {
        at_removal.push(exported_text(&s));
        Ok(())
    };
    let report = remove_fixtures(&s, &mut remover);
    assert_eq!(at_removal.len(), 1, "{}", report.render_text());
    assert!(at_removal[0].contains("head text"), "{}", at_removal[0]);
    for tail in &tails {
        let text = tail.content();
        assert!(at_removal[0].contains(text), "{text:?} was not exported");
    }
    assert_eq!(only_entry(&report).0, EntryStatus::DrawerRemoved);
}

/// Put a drawer row that does not decode into the store of the palace at `dir`.
fn add_undecodable_row(dir: &Path, id: uuid::Uuid) {
    use crate::engine::store::kg_store::DRAWERS;
    let db = redb::Database::create(dir.join("kg.redb")).expect("open store");
    let wtx = db.begin_write().expect("begin");
    {
        let mut table = wtx.open_table(DRAWERS).expect("drawers");
        table
            .insert(id.into_bytes().as_slice(), [0xFFu8; 4].as_slice())
            .expect("bad row");
    }
    wtx.commit().expect("commit");
}

/// Why (#14294): a drawer row that does not decode is still a memory, so its
/// palace is not empty and must not go to the trash.
/// What: an idle palace whose only row does not decode, and a palace that has
/// such a row beside good ones. The dry run lists both as unreadable and
/// neither as empty. An apply whose reviewed list names the first as empty,
/// at its current size and mtime, leaves it in place.
/// Test: itself.
#[test]
fn a_palace_with_undecodable_rows_is_unreadable_and_never_moved() {
    let s = scene(0);
    let dir = s.root.join("old-empty");
    add_undecodable_row(&dir, uuid::Uuid::new_v4());
    add_undecodable_row(&s.root.join("busy"), uuid::Uuid::new_v4());
    let dry = scan(&s.root, s.now).expect("scan");
    let listed_empty = dry
        .items
        .iter()
        .any(|i| i.class == ReclaimClass::EmptyPalace);

    let mut list = review(&s);
    list.items = vec![ReclaimItem {
        class: ReclaimClass::EmptyPalace,
        palace: Some("old-empty".into()),
        path: dir.clone(),
        bytes: tree_bytes(&dir),
        mtime_unix: mtime_unix(&dir),
        drawer_id: None,
        reason: "0 drawers".into(),
    }];
    let (report, _) = run(&s, &list, |_| Ok(()));
    let report = report.expect("apply");
    let moved = !dir.join("kg.redb").is_file();

    assert_eq!(
        (listed_empty, moved),
        (false, false),
        "(listed as empty, moved to trash)\n{}{}",
        dry.render_text(),
        report.render_text()
    );
    let unreadable: Vec<&str> = dry.unreadable.iter().map(|(p, _)| p.as_str()).collect();
    assert_eq!(unreadable, ["busy", "old-empty"], "{}", dry.render_text());
    assert_eq!(report.not_applied(), 1, "{}", report.render_text());
}

/// Why (#14285): a part that cannot be read cannot be exported, so removing
/// the head would lose it.
/// What: part 3 is absent in one scene and an undecodable row in the other.
/// Neither may ask for a removal.
/// Test: itself.
#[test]
fn a_split_with_an_unreadable_part_removes_nothing() {
    for corrupt in [false, true] {
        let mut head = drawer("User: say hi\n\nAssistant: head text", &["turn"]);
        let mut tails = split_tails(&mut head, 3);
        let lost = tails.pop().expect("part 3");
        let s = scene_with(vec![head], tails);
        if corrupt {
            add_undecodable_row(&s.root.join("busy"), lost.id);
        }
        let mut calls = 0;
        let mut remover = |_: &str, _: &str| -> Result<()> {
            calls += 1;
            Ok(())
        };
        let report = remove_fixtures(&s, &mut remover);
        let (status, detail) = only_entry(&report);
        assert_eq!(calls, 0, "corrupt={corrupt}: a removal was sent: {detail}");
        assert_eq!(status, EntryStatus::Failed, "corrupt={corrupt}: {detail}");
        assert!(detail.contains("nothing was removed"), "{detail}");
    }
}

/// Why (#13235): a daemon that answers `-32008` has removed the drawer, so its
/// export is the only copy. #14232: this daemon no longer answers it.
/// What: the remover answers the wire error -32008. The fixture's export must
/// stay, and its entry must read removed with a note naming the lost record.
/// Test: itself.
#[test]
fn reclaim_keeps_the_export_when_the_removal_audit_record_is_lost() {
    let s = scene(1);
    let lost = "drawer removed; audit record lost";
    let mut remover = |_: &str, _: &str| -> Result<()> {
        Err(RpcError::new(crate::transport::CODE_UNAUDITED_REMOVAL, lost).into())
    };
    let report = remove_fixtures(&s, &mut remover);
    let export = export_of(&s, s.fixtures[0].id);
    assert!(export.is_file(), "the only copy: {}", report.render_text());
    let (status, detail) = only_entry(&report);
    assert_eq!(status, EntryStatus::DrawerRemoved, "{detail}");
    assert!(detail.contains("audit record"), "{detail}");
    assert_says(&report, "removed:", &export);
}

/// Why (#13235): the test above builds the wire `RpcError` itself, so it never
/// runs `client::call_at`, the path the production remover takes. A `call_at`
/// that flattened the daemon's error to text would leave it green while
/// reclaim deleted exports again.
/// What: a fake daemon on a temp socket answers `memory.drawer_delete` with
/// code -32008; the real `call_at` must return an error that
/// [`removal_audit_lost`] recognises.
/// Test: itself. Reverted to `anyhow!("{method} failed: ...")`, `call_at`
/// leaves no `RpcError` in the chain, so `removal_audit_lost` reads false.
#[tokio::test]
async fn call_at_keeps_the_unaudited_removal_code_where_reclaim_finds_it() {
    use std::sync::Arc;
    use trusty_common::uds::server::{RpcRouter, RpcServeOptions, serve_until};

    // No `memory.protocol` method: `call_at` treats this as a daemon that
    // predates the handshake and still sends the call.
    let router = RpcRouter::new().typed::<serde_json::Value, serde_json::Value, _, _>(
        "memory.drawer_delete",
        |_| async {
            Err(RpcError::new(
                crate::transport::CODE_UNAUDITED_REMOVAL,
                "drawer removed; audit record lost",
            ))
        },
    );
    let dir = tempfile::tempdir().expect("tempdir");
    let socket = dir.path().join("fake-memory.sock");
    let listener = trusty_common::uds::bind_hardened(&socket).expect("bind");
    let (_stop, shutdown) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        serve_until(
            &listener,
            Arc::new(router),
            RpcServeOptions::default(),
            async {
                let _ = shutdown.await;
            },
        )
        .await;
    });

    let err = crate::client::call_at(
        &socket,
        "memory.drawer_delete",
        serde_json::json!({ "palace_id": "busy", "drawer_id": "d1" }),
        Duration::from_secs(10),
    )
    .await
    .expect_err("the fake daemon refuses the delete");

    assert!(
        removal_audit_lost(&err),
        "call_at must keep the wire code -32008 in the chain: {err:#}"
    );
}
