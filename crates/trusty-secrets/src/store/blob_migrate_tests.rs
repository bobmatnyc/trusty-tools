//! Tests for the vault blob migration (#10524). Every store is the
//! in-memory fake; none touches the login Keychain. Each failure-arm test
//! asserts the old items still read, so a variant that went on past the
//! failure (a fail-open migration) goes red.
//!
//! Test: itself.

use std::sync::Arc;

use super::*;
use crate::store::mem_items::MemItems;
use crate::store::vault_blob::ItemStore;

const VALUE_A: &str = "sk-fake-migrate-a1";
const VALUE_B: &str = "sk-fake-migrate-b2";

fn vault() -> VaultName {
    VaultName::new("trusty/acme/web").unwrap()
}

fn key(name: &str) -> SecretKey {
    SecretKey::new(name).unwrap()
}

/// The legacy ids of `A_KEY` and `B_KEY` in the vault.
fn legacy() -> Vec<ItemId> {
    legacy_items(&[(vault(), vec![key("A_KEY"), key("B_KEY")])])
}

/// Per-item items: two values and `A_KEY`'s deny.
fn seeded() -> (Arc<MemItems>, BlobStore) {
    let deny = control_item_id(ControlItem::AgentDeny, &vault(), Some(&key("A_KEY")));
    let items = Arc::new(MemItems::with(&[
        (&value_item(&vault(), &key("A_KEY")), VALUE_A),
        (&value_item(&vault(), &key("B_KEY")), VALUE_B),
        (&deny, "1"),
    ]));
    let store = BlobStore::new(Arc::clone(&items) as Arc<dyn ItemStore>);
    (items, store)
}

fn a() -> ItemId {
    value_item(&vault(), &key("A_KEY"))
}

/// The old per-item layout still answers: no blob, `A_KEY` reads its value.
fn still_per_item(items: &MemItems, store: &BlobStore) {
    assert!(
        items.raw(&ItemId::blob()).is_none(),
        "a blob was left behind"
    );
    assert_eq!(store.get(&a()).unwrap().unwrap().as_str(), VALUE_A);
}

/// Why: #10524 AC2 — migrate writes a verified backup and blob holding every
/// present item, keeps the old items, and a second run changes nothing; a
/// dry run writes nothing at all.
/// Test: itself.
#[test]
fn migrate_moves_every_item_behind_a_backup_and_is_idempotent() {
    let (items, store) = seeded();
    let dry = migrate(&store, &legacy(), true).unwrap();
    assert_eq!(dry.items, 3);
    assert!(items.raw(&ItemId::backup()).is_none(), "a dry run wrote");
    still_per_item(&items, &store);

    let report = migrate(&store, &legacy(), false).unwrap();
    assert_eq!(report.items, 3);
    assert_eq!(
        report.keys,
        ["trusty/acme/web/A_KEY", "trusty/acme/web/B_KEY"]
    );
    let backup = store.read_blob_at(&ItemId::backup()).unwrap().unwrap();
    assert!(backup.same_as(&store.read_blob().unwrap().unwrap()));
    assert_eq!(
        items.raw(&a()).as_deref(),
        Some(VALUE_A),
        "an old item was deleted"
    );
    assert_eq!(store.get(&a()).unwrap().unwrap().as_str(), VALUE_A);

    let again = migrate(&store, &legacy(), false).unwrap();
    assert!(again.already);
    assert_eq!(again.items, 3);
}

/// Why: #10524 AC2 error arms — a backup or blob step that fails, or reads
/// back other than it wrote, leaves no blob, so every read stays on the old
/// items. A variant that wrote the blob anyway, or kept a mismatched one,
/// fails `still_per_item`.
/// Test: itself.
#[test]
fn migrate_failure_at_any_step_leaves_the_old_items_readable() {
    type Fault = fn(&MemItems);
    let arms: [(&str, Fault); 4] = [
        ("backup write fails", |m| {
            m.fail_write.lock().unwrap().insert(ItemId::backup());
        }),
        ("backup verify mismatch", |m| {
            m.garble_write.lock().unwrap().insert(ItemId::backup());
        }),
        ("blob write fails", |m| {
            m.fail_write.lock().unwrap().insert(ItemId::blob());
        }),
        ("blob verify mismatch", |m| {
            m.garble_write.lock().unwrap().insert(ItemId::blob());
        }),
    ];
    for (arm, arm_fault) in arms {
        let (items, store) = seeded();
        arm_fault(&items);
        let err = migrate(&store, &legacy(), false).unwrap_err().to_string();
        assert!(
            !err.contains(VALUE_A) && !err.contains(VALUE_B),
            "{arm}: {err}"
        );
        still_per_item(&items, &store);
        assert_eq!(
            items
                .raw(&ItemId::new("trusty/acme/web", "B_KEY"))
                .as_deref(),
            Some(VALUE_B),
            "{arm}"
        );
    }
}

/// Why: #10524 — a mismatched blob that cannot be deleted must say so and
/// name the recovery; reads then fail closed rather than read a short blob.
/// Test: itself.
#[test]
fn migrate_blob_mismatch_that_cannot_be_removed_names_rollback() {
    let (items, store) = seeded();
    items.garble_write.lock().unwrap().insert(ItemId::blob());
    *items.delete_budget.lock().unwrap() = Some(0);
    let err = migrate(&store, &legacy(), false).unwrap_err().to_string();
    assert!(err.contains("--rollback"), "{err}");
    assert_eq!(items.raw(&a()).as_deref(), Some(VALUE_A));
}

/// Why: #10524 AC2 — finish deletes the old items only with a blob and a
/// backup present; a delete that fails midway stops, names the count, and
/// leaves the rest; running it again completes. A variant that skipped the
/// failure and reported success fails the error assertion.
/// Test: itself.
#[test]
fn finish_stops_midway_on_a_failed_delete_and_resumes() {
    let (items, store) = seeded();
    assert!(
        finish(&store, &legacy(), false).is_err(),
        "finished with no blob"
    );
    still_per_item(&items, &store);
    migrate(&store, &legacy(), false).unwrap();
    *items.delete_budget.lock().unwrap() = Some(1);
    let err = finish(&store, &legacy(), false).unwrap_err().to_string();
    assert!(err.contains("after deleting"), "{err}");
    assert_eq!(
        items
            .raw(&ItemId::new("trusty/acme/web", "B_KEY"))
            .as_deref(),
        Some(VALUE_B)
    );
    assert_eq!(store.get(&a()).unwrap().unwrap().as_str(), VALUE_A);
    *items.delete_budget.lock().unwrap() = None;
    finish(&store, &legacy(), false).unwrap();
    assert!(items.raw(&a()).is_none());
    assert_eq!(store.get(&a()).unwrap().unwrap().as_str(), VALUE_A);
}

/// Why: #10524 AC2 — finish refuses with no backup, deleting nothing.
/// Test: itself.
#[test]
fn finish_without_a_backup_deletes_nothing() {
    let (items, store) = seeded();
    migrate(&store, &legacy(), false).unwrap();
    items.delete(&ItemId::backup()).unwrap();
    assert!(finish(&store, &legacy(), false).is_err());
    assert_eq!(items.raw(&a()).as_deref(), Some(VALUE_A));
}

/// Why: #10524 AC2 rollback — restores every blob item (with writes made
/// after the migration) to its own item, then deletes the blob; the backup
/// stays. A dry run changes nothing; a second run is a no-op.
/// Test: itself.
#[test]
fn rollback_restores_the_per_item_layout_with_later_writes() {
    let (items, store) = seeded();
    migrate(&store, &legacy(), false).unwrap();
    finish(&store, &legacy(), false).unwrap();
    store.put(&a(), Some("after-migrate")).unwrap();
    let dry = rollback(&store, true).unwrap();
    assert_eq!((dry.items, dry.source), (3, Some("blob")));
    assert!(items.raw(&a()).is_none(), "a dry run wrote");
    rollback(&store, false).unwrap();
    assert!(items.raw(&ItemId::blob()).is_none());
    assert!(items.raw(&ItemId::backup()).is_some());
    assert_eq!(store.get(&a()).unwrap().unwrap().as_str(), "after-migrate");
    assert!(rollback(&store, false).unwrap().already);
}

/// Why: #10524 rollback error arms — no backup changes nothing; a failed
/// item write stops with the blob still in place, so reads are unchanged; a
/// corrupt blob restores from the backup. A variant that deleted the blob
/// after a failed write would lose `B_KEY` and fail this test.
/// Test: itself.
#[test]
fn rollback_fails_closed_without_a_backup_or_on_a_failed_write() {
    let (items, store) = seeded();
    migrate(&store, &legacy(), false).unwrap();
    finish(&store, &legacy(), false).unwrap();
    let backup = items.raw(&ItemId::backup()).unwrap();
    items.delete(&ItemId::backup()).unwrap();
    assert!(
        rollback(&store, false).is_err(),
        "rolled back with no backup"
    );
    assert!(items.raw(&ItemId::blob()).is_some());

    items.put_raw(&ItemId::backup(), &backup);
    let b = ItemId::new("trusty/acme/web", "B_KEY");
    items.fail_write.lock().unwrap().insert(b.clone());
    assert!(rollback(&store, false).is_err());
    assert!(
        items.raw(&ItemId::blob()).is_some(),
        "the blob went after a failed write"
    );
    assert_eq!(store.get(&b).unwrap().unwrap().as_str(), VALUE_B);

    items.fail_write.lock().unwrap().clear();
    items.put_raw(&ItemId::blob(), "corrupt");
    let report = rollback(&store, false).unwrap();
    assert_eq!(report.source, Some("backup"));
    assert_eq!(store.get(&b).unwrap().unwrap().as_str(), VALUE_B);
}

/// Backup slot `n` (n >= 1), spelled out so the test does not lean on the
/// code under test.
fn slot(n: usize) -> ItemId {
    ItemId::new(crate::store::vault_blob::BACKUP_SERVICE, format!("v1.{n}"))
}

/// Why: #12479 — migrate must never replace a backup. After a migrate and a
/// rollback, a second migrate adds a backup in slot 1 holding the current
/// values and leaves slot 0 byte-for-byte. The pre-fix migrate overwrote
/// the one backup item.
/// Test: itself.
#[test]
fn migrate_with_an_existing_backup_adds_a_second_and_keeps_the_first() {
    let (items, store) = seeded();
    migrate(&store, &legacy(), false).unwrap();
    rollback(&store, false).unwrap();
    let first = items.raw(&ItemId::backup()).unwrap();
    store.put(&a(), Some("after-rollback")).unwrap();

    migrate(&store, &legacy(), false).unwrap();
    assert_eq!(
        items.raw(&ItemId::backup()).as_deref(),
        Some(first.as_str())
    );
    let second = items.raw(&slot(1)).expect("no second backup");
    let second = Blob::decode(&slot(1), &second).unwrap();
    assert_eq!(second.get(&a()), Some("after-rollback"));
    assert!(second.same_as(&store.read_blob().unwrap().unwrap()));
    assert!(items.raw(&slot(2)).is_none());
}

/// Why: #12479 — rollback must restore from the newest backup that
/// decodes and never trust one that does not. Slot 0 holds the first
/// value, slot 1 a later one, slot 2 is corrupt; a lost-blob rollback must
/// restore slot 1's value and leave every slot as it was. The pre-fix
/// rollback read slot 0 only.
/// Test: itself.
#[test]
fn rollback_picks_the_newest_backup_that_decodes() {
    let (items, store) = seeded();
    migrate(&store, &legacy(), false).unwrap();
    finish(&store, &legacy(), false).unwrap();
    items.delete(&ItemId::blob()).unwrap();
    let mut newer = Blob::default();
    newer.insert(a(), "newer-a");
    let newer = newer.encode().unwrap();
    items.put_raw(&slot(1), &newer);
    items.put_raw(&slot(2), "corrupt");

    let report = rollback(&store, false).unwrap();
    assert_eq!(report.source, Some("backup"));
    assert_eq!(items.raw(&a()).as_deref(), Some("newer-a"));
    assert_eq!(items.raw(&slot(1)).as_deref(), Some(newer.as_str()));
    assert_eq!(items.raw(&slot(2)).as_deref(), Some("corrupt"));
}

/// How long a test deadline runs (#12590).
const SHORT: std::time::Duration = std::time::Duration::from_millis(300);
/// How long a held Keychain call or write lock stays held (#12590).
const HOLD: std::time::Duration = std::time::Duration::from_secs(3);
/// How far past [`SHORT`] a bounded step may still answer (#12590); under
/// [`HOLD`] minus [`SHORT`], so the pre-fix wait still fails.
const SLACK: std::time::Duration = std::time::Duration::from_millis(1500);

/// Hold the next read of `id` for [`HOLD`]: an unanswered Keychain prompt.
fn hold_read(items: &MemItems, id: &ItemId) {
    *items.read_hook.lock().unwrap() = Some(crate::store::mem_items::ReadHook(
        id.clone(),
        Box::new(|| std::thread::sleep(HOLD)),
    ));
}

/// Why: #12590 AC1 — a legacy item read that never answers (an unanswered
/// Keychain prompt) held `migrate`, dry run and real, until the router gave
/// up, and the real run then wrote its backup and blob after the reply. The
/// read must be bounded by the request deadline, fail with a time-out, and
/// leave no write behind: no backup, no blob, the per-item layout intact.
/// The pre-fix migrate waited [`HOLD`], then succeeded and wrote.
/// Test: itself.
#[test]
fn migrate_with_a_legacy_read_that_never_answers_fails_before_the_deadline() {
    for dry_run in [true, false] {
        let (items, store) = seeded();
        hold_read(&items, &value_item(&vault(), &key("B_KEY")));
        let started = std::time::Instant::now();
        let result =
            crate::store::deadline::within(started + SHORT, || migrate(&store, &legacy(), dry_run));
        let took = started.elapsed();
        assert!(took < SHORT + SLACK, "dry_run={dry_run}: took {took:?}");
        assert!(
            matches!(result, Err(SecretsError::Timeout { .. })),
            "dry_run={dry_run}: {result:?}"
        );
        // #12590: wait out the held read, so a late write would show.
        std::thread::sleep(HOLD);
        let writes = items
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(op, _)| *op != "read")
            .count();
        assert_eq!(writes, 0, "dry_run={dry_run}: a timed-out migrate wrote");
        assert!(items.raw(&ItemId::backup()).is_none(), "a backup landed");
        still_per_item(&items, &store);
    }
}

/// Why: #12590 AC1 — `migrate` took the blob's write lock with no bound, so
/// a migrate stuck on a prompt made the next one wait past the deadline.
/// Waiting for the lock must stop at the request deadline with a time-out,
/// before any Keychain call. The pre-fix migrate waited [`HOLD`].
/// Test: itself.
#[test]
fn migrate_waiting_on_a_held_write_lock_fails_before_the_deadline() {
    let (items, store) = seeded();
    let store = Arc::new(store);
    let (locked, held) = std::sync::mpsc::channel();
    let holder = {
        let store = Arc::clone(&store);
        std::thread::spawn(move || {
            let _writes = store.write_lock();
            locked.send(()).unwrap();
            std::thread::sleep(HOLD);
        })
    };
    held.recv().unwrap();
    let started = std::time::Instant::now();
    let result =
        crate::store::deadline::within(started + SHORT, || migrate(&store, &legacy(), true));
    let took = started.elapsed();
    holder.join().unwrap();
    assert!(took < SHORT + SLACK, "took {took:?}");
    assert!(
        matches!(result, Err(SecretsError::Timeout { .. })),
        "{result:?}"
    );
    assert_eq!(
        items.read_count(),
        0,
        "it read the Keychain without the lock"
    );
}

/// Hold the next write or delete of `id` for [`HOLD`]: a Keychain change
/// still under way at the deadline (#12590).
fn hold_change(items: &MemItems, id: &ItemId) {
    *items.change_hook.lock().unwrap() = Some(crate::store::mem_items::ReadHook(
        id.clone(),
        Box::new(|| std::thread::sleep(HOLD)),
    ));
}

/// How many `op` calls the fake has logged.
fn calls_of(items: &MemItems, op: &str) -> usize {
    let calls = items.calls.lock().unwrap();
    calls.iter().filter(|(logged, _)| *logged == op).count()
}

/// Why: #12590 — `finish` checked the deadline once, before its delete
/// loop, so a step held in one delete past the deadline went on deleting
/// every later legacy item after the reply. No delete may start past the
/// deadline, and the stop names the step and how many items were done.
/// The pre-fix `finish` deleted every item and answered `Ok`.
/// Test: itself.
#[test]
fn finish_held_past_the_deadline_starts_no_later_delete() {
    let (items, store) = seeded();
    migrate(&store, &legacy(), false).unwrap();
    let ids = legacy();
    hold_change(&items, &ids[0]);
    let before = calls_of(&items, "delete");
    let progress = Progress::default();
    let started = std::time::Instant::now();
    let result = crate::store::deadline::within(started + SHORT, || {
        finish_with(&store, &ids, false, &progress)
    });
    let Err(
        err @ SecretsError::Timeout {
            operation: "write", ..
        },
    ) = result
    else {
        panic!("finish went on past the deadline: {result:?}");
    };
    assert_eq!(
        calls_of(&items, "delete") - before,
        1,
        "a delete started after the deadline"
    );
    let step = progress.current();
    assert_eq!(
        step,
        Step::Finishing {
            done: 1,
            of: ids.len()
        }
    );
    let text = bounds::stop_reason(step, &err, None).unwrap();
    let want = format!("deleting the old per-item items, 1 of {} done", ids.len());
    assert!(text.contains(&want), "{text}");
    assert_eq!(
        items.raw(&a()).as_deref(),
        Some(VALUE_A),
        "a later item went"
    );
}

/// Why: #12590 — `rollback` checked the deadline once, before its write
/// loop, so a step held in one write past the deadline went on writing every
/// item and then deleted the blob after the reply. No write or delete may
/// start past the deadline; the blob stays, so reads are unchanged. The
/// pre-fix `rollback` wrote every item, deleted the blob and answered `Ok`.
/// Test: itself.
#[test]
fn rollback_past_the_deadline_starts_no_later_write() {
    let (items, store) = seeded();
    migrate(&store, &legacy(), false).unwrap();
    finish(&store, &legacy(), false).unwrap();
    let raw = items.raw(&ItemId::blob()).unwrap();
    let blob = Blob::decode(&ItemId::blob(), &raw).unwrap();
    let first = blob.items().next().map(|(id, _)| id.clone()).unwrap();
    hold_change(&items, &first);
    let (writes, deletes) = (calls_of(&items, "write"), calls_of(&items, "delete"));
    let progress = Progress::default();
    let started = std::time::Instant::now();
    let result =
        crate::store::deadline::within(started + SHORT, || rollback_with(&store, false, &progress));
    assert!(
        matches!(
            result,
            Err(SecretsError::Timeout {
                operation: "write",
                ..
            })
        ),
        "rollback went on past the deadline: {result:?}"
    );
    assert_eq!(
        calls_of(&items, "write") - writes,
        1,
        "a later write started"
    );
    assert_eq!(calls_of(&items, "delete"), deletes, "a delete started");
    assert_eq!(items.raw(&ItemId::blob()), Some(raw), "the blob went");
    assert_eq!(
        progress.current(),
        Step::RollingBack {
            done: 1,
            of: blob.len()
        }
    );
}

/// Why: past the deadline a lost-blob rollback must write nothing, and its dry run must stay `Ok` without entering a write step.
/// Test: itself.
// #12725: kills the mutant that deletes `!` before `dry_run` in `rollback_with`.
#[test]
fn lost_blob_rollback_past_the_deadline_writes_nothing_and_its_dry_run_stays_ok() {
    for dry_run in [false, true] {
        let (items, store) = seeded();
        migrate(&store, &legacy(), false).unwrap();
        finish(&store, &legacy(), false).unwrap();
        items.delete(&ItemId::blob()).unwrap();
        // The first per-item read inside the restore outlasts the deadline.
        hold_read(&items, &a());
        let (writes, deletes) = (calls_of(&items, "write"), calls_of(&items, "delete"));
        let progress = Progress::default();
        let started = std::time::Instant::now();
        let result = crate::store::deadline::within(started + SHORT, || {
            rollback_with(&store, dry_run, &progress)
        });
        if dry_run {
            let report = result.unwrap();
            assert_eq!(report.source, Some("backup"));
            // A dry run never enters a write step.
            assert_eq!(
                progress.current(),
                Step::Probe,
                "dry run entered a write step"
            );
        } else {
            assert!(
                matches!(
                    result,
                    Err(SecretsError::Timeout {
                        operation: "write",
                        ..
                    })
                ),
                "rollback went on past the deadline: {result:?}"
            );
        }
        assert_eq!(
            calls_of(&items, "write"),
            writes,
            "dry_run={dry_run}: a write started"
        );
        assert_eq!(
            calls_of(&items, "delete"),
            deletes,
            "dry_run={dry_run}: a delete started"
        );
        assert!(
            items.raw(&a()).is_none(),
            "dry_run={dry_run}: an item came back"
        );
        assert!(items.raw(&ItemId::blob()).is_none(), "a blob appeared");
    }
}
