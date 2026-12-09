//! The vault blob through the server: `secrets.migrate`, then one Keychain
//! read at `secrets.unlock` (#10524, owner ruling 2026-11-19).
//!
//! A child of `session_cache_tests`, so it shares the fixture, the fake
//! process table and the method-body helpers. The Keychain is the blob
//! backend over the in-memory item store; no test reads or writes the login
//! Keychain. The fake's read counter stands in for prompts: every Keychain
//! read is one.
//!
//! Test: itself.

use crate::server::audit::MigrationAudit;
use crate::server::migrate;
use crate::server::unlock;
use crate::store::BlobKeychain;
use crate::store::ControlItem;
use crate::store::grant_cache::{DropReason, Status};
use crate::store::mem_items::{MemItems, ReadHook};
use crate::store::vault_blob::{BlobStore, ItemId, ItemStore};

use super::*;

const KEYS: [&str; 3] = ["KEY_ONE", "KEY_TWO", "KEY_THREE"];

/// A state whose Keychain is the blob backend over `items`, holding
/// [`KEYS`] in the per-item layout, and an exec grant for them.
fn blob_state(fx: &Fixture) -> (Arc<MemItems>, State, String) {
    let items = Arc::new(MemItems::default());
    let store = Arc::new(BlobStore::new(Arc::clone(&items) as Arc<dyn ItemStore>));
    let kc: Arc<dyn SecretBackend> = Arc::new(BlobKeychain::new(store));
    let seed = SecretStore::new(Arc::clone(&kc), NamesIndex::at(&fx.settings.index_root));
    for (n, name) in KEYS.iter().enumerate() {
        let value = SecretValue::new(format!("{SENTINEL_VALUE}-{n}"));
        seed.set(&vault(PROJECT_VAULT), &key(name), &value).unwrap();
    }
    select(fx, "keychain");
    let base = fx.backends();
    let factory: BackendFactory = Arc::new(move |id: &BackendId| match id.as_str() {
        "keychain" => Ok(Arc::clone(&kc)),
        _ => base(id),
    });
    let mut state = fx.state(factory);
    state.grants = Arc::new(GrantRegistry::new(
        procs_with_me(),
        Arc::new(FakeClock::at(T0)),
        DEFAULT_MAX_TTL,
    ));
    state.power = Arc::new(NoPower);
    // #11538: act as a Keychain build, so `hold_blob` runs on Linux CI too.
    state.keychain_compiled = true;
    let token = grant_in(&state, &fx.project(), &KEYS);
    (items, state, token)
}

/// A power source that starts, stays alive and never fires.
struct NoPower;

impl crate::server::power::PowerSource for NoPower {
    fn subscribe(
        &self,
        _: crate::server::power::PowerHook,
    ) -> Result<crate::server::power::Subscription, crate::server::power::WatchError> {
        Ok(crate::server::power::Subscription::new(|| ()))
    }

    fn alive(&self) -> bool {
        true
    }
}

fn step(state: &State, step: &str, dry_run: bool) -> Result<Value, ErrorKind> {
    migrate::migrate(
        state,
        caller(),
        json!({"project": "ignored", "step": step, "dry_run": dry_run}),
    )
}

/// Read every key in [`KEYS`] through `secrets.resolve`.
fn read_all(state: &State, token: &str) {
    for (n, name) in KEYS.iter().enumerate() {
        assert_eq!(
            value_of(state, token, name),
            format!("{SENTINEL_VALUE}-{n}")
        );
    }
}

fn migrations(fx: &Fixture) -> Vec<MigrationAudit> {
    records(fx)
        .into_iter()
        .filter(|r| r.method == AuditMethod::Migrate)
        .filter_map(|r| r.migration)
        .collect()
}

/// Why: #10524 AC1 — after `migrate`, `unlock` reads the Keychain exactly
/// once (the one prompt) and every later read of every key, values and the
/// agent-deny lookups alike, reads it no more; `lock` returns reads to the
/// Keychain. A variant that held no blob reads once per key and fails.
/// Test: itself.
#[test]
fn migrate_then_unlock_reads_the_keychain_once() {
    let fx = fixture();
    let (items, state, token) = blob_state(&fx);
    let moved = step(&state, "migrate", false).unwrap();
    assert_eq!(moved["keys"].as_array().unwrap().len(), KEYS.len());
    assert!(items.raw(&ItemId::blob()).is_some());

    let before = items.read_count();
    let answer = unlock::unlock(&state, caller(), json!({"project": "ignored"})).unwrap();
    assert_eq!(answer["blob_held"], true);
    assert_eq!(
        items.read_count(),
        before + 1,
        "unlock read more than the blob"
    );
    for _ in 0..2 {
        read_all(&state, &token);
    }
    assert_eq!(
        items.read_count(),
        before + 1,
        "a read under the grant prompted"
    );

    unlock::lock(&state, caller(), json!({})).unwrap();
    read_all(&state, &token);
    assert!(
        items.read_count() > before + 1,
        "a read after lock was served"
    );
}

/// Why: #10524 AC1 fail closed — a blob unlock cannot read, or cannot hold,
/// opens no grant, and the drop is audited as a fault. A variant that kept
/// the grant open without the blob fails the `Off` assertion.
/// Test: itself.
#[test]
fn unlock_with_an_unreadable_blob_opens_no_grant() {
    let fx = fixture();
    let (items, state, _) = blob_state(&fx);
    step(&state, "migrate", false).unwrap();
    items.fail_read.lock().unwrap().insert(ItemId::blob());
    let refused = unlock::unlock(&state, caller(), json!({"project": "ignored"}));
    assert_eq!(refused, Err(ErrorKind::BackendFailed));
    assert_eq!(state.cache.grant().check(), Status::Off);
    assert!(
        records(&fx)
            .iter()
            .any(|r| r.method == AuditMethod::GrantDrop && r.grant_drop == Some(DropReason::Fault))
    );
}

/// Why: #10524 — an agent, or an unreadable ancestry, never migrates; the
/// Keychain is untouched and the refusal is audited.
/// Test: itself.
#[test]
fn migrate_by_agent_descendant_is_refused_and_changes_nothing() {
    let fx = fixture();
    let (items, mut state, _) = blob_state(&fx);
    let procs = procs_with_me();
    procs.set_agent(10);
    state.grants = Arc::new(GrantRegistry::new(
        procs,
        Arc::new(FakeClock::at(T0)),
        DEFAULT_MAX_TTL,
    ));
    assert_eq!(
        step(&state, "migrate", false),
        Err(ErrorKind::AgentUseRefused)
    );
    let refused = migrate::migrate(
        &state,
        Caller::new(Some(999_999)),
        json!({"project": "x", "step": "migrate"}),
    );
    assert_eq!(refused, Err(ErrorKind::AgentUseRefused));
    assert!(items.raw(&ItemId::blob()).is_none());
    assert!(items.raw(&ItemId::backup()).is_none());
    let denied = records(&fx)
        .iter()
        .filter(|r| r.method == AuditMethod::Migrate && r.decision == AuditDecision::Deny)
        .count();
    assert_eq!(denied, 2);
}

/// Why: #10524 AC3 — each migrate, finish and rollback call leaves one
/// record with its step, counts and key names; a failed step adds a fixed
/// reason; no value reaches the audit log. A migration ends a live grant.
/// Test: itself.
#[test]
fn migrate_records_counts_and_names_never_values() {
    let fx = fixture();
    let (items, state, _) = blob_state(&fx);
    assert_eq!(
        step(&state, "rollback", false),
        Err(ErrorKind::BackendFailed)
    );
    step(&state, "migrate", true).unwrap();
    unlock::unlock(&state, caller(), json!({"project": "ignored"})).unwrap();
    step(&state, "migrate", false).unwrap();
    assert_eq!(
        state.cache.grant().check(),
        Status::Off,
        "a grant outlived the migration"
    );
    step(&state, "finish", false).unwrap();
    let back = step(&state, "rollback", false).unwrap();
    assert_eq!(back["source"], "blob");
    assert!(items.raw(&ItemId::blob()).is_none());

    let all = migrations(&fx);
    assert_eq!(all.len(), 5);
    assert!(
        all[0]
            .failure
            .as_deref()
            .is_some_and(|f| f.contains("no migration backup"))
    );
    assert!(all[1].dry_run);
    for audit in &all[1..] {
        assert_eq!(audit.keys.len(), KEYS.len(), "{audit:?}");
        assert!(audit.failure.is_none());
    }
    let text = std::fs::read_to_string(&fx.settings.audit_log).unwrap();
    assert!(
        !text.contains(SENTINEL_VALUE),
        "a value reached the audit log"
    );
}

/// The owner vault of the fixture's `Acme/Web` remote.
const OWNER_VAULT: &str = "trusty/acme";
const OWNER_VALUE: &str = "sk-fake-owner-pat";
/// A Keychain item outside trusty's namespace, and what the fake reader holds.
const ITEM_SERVICE: &str = "gh:github.com";
const ITEM_ACCOUNT: &str = "octocat";
const ITEM_VALUE: &str = "sk-fake-gh-item";

fn fake_item(
    service: &crate::api::methods::KeychainLabel,
    account: &crate::api::methods::KeychainLabel,
) -> Result<Option<SecretValue>, SecretsError> {
    let held = service.as_str() == ITEM_SERVICE && account.as_str() == ITEM_ACCOUNT;
    Ok(held.then(|| SecretValue::new(ITEM_VALUE)))
}

/// Why: #10524 x #10998 — a named copy made before the migration (one from
/// a vault key, one from a Keychain item outside trusty's namespace) keeps
/// reading its value after `migrate` and after `migrate --finish`, and
/// `--finish` never removes a copy's source: the vault key now lives in the
/// blob, the outside item is never touched. A variant whose `finish` deletes
/// a copied key, or whose `migrate` skips it, fails the reads below.
/// Test: itself.
#[test]
fn named_copy_reads_correctly_after_migrate_finish_10524() {
    let fx = fixture();
    let (items, mut state, _) = blob_state(&fx);
    state.keychain_item_read = fake_item;
    let kc = state.open(&BackendId::keychain()).unwrap();
    let seed = SecretStore::new(Arc::clone(&kc), NamesIndex::at(&fx.settings.index_root));
    seed.set(
        &vault(OWNER_VAULT),
        &key("GH_PAT"),
        &SecretValue::new(OWNER_VALUE),
    )
    .unwrap();

    let copy = |source: Value, to: &str| {
        let params = json!({"project": fx.project(), "from_backend": "keychain",
            "to_backend": "keychain", "keys": [to], "source": source});
        methods::copy(&state, caller(), params).unwrap();
    };
    copy(
        json!({"vault": {"vault": OWNER_VAULT, "key": "GH_PAT"}}),
        "FROM_VAULT",
    );
    copy(
        json!({"keychain_item": {"service": ITEM_SERVICE, "account": ITEM_ACCOUNT}}),
        "FROM_ITEM",
    );

    let read = |v: &str, k: &str| {
        kc.get(&vault(v), &key(k))
            .unwrap()
            .map(|s| s.expose().to_owned())
    };
    let check = |when: &str| {
        for (v, k, want) in [
            (PROJECT_VAULT, "FROM_VAULT", OWNER_VALUE),
            (PROJECT_VAULT, "FROM_ITEM", ITEM_VALUE),
            (OWNER_VAULT, "GH_PAT", OWNER_VALUE),
        ] {
            assert_eq!(read(v, k).as_deref(), Some(want), "{when}: {v}/{k}");
        }
        assert_eq!(
            (fake_item)(
                &crate::api::methods::KeychainLabel::new(ITEM_SERVICE).unwrap(),
                &crate::api::methods::KeychainLabel::new(ITEM_ACCOUNT).unwrap(),
            )
            .unwrap()
            .map(|s| s.expose().to_owned())
            .as_deref(),
            Some(ITEM_VALUE),
            "{when}: the outside item"
        );
    };
    check("before migrate");

    step(&state, "migrate", false).unwrap();
    check("after migrate");

    step(&state, "finish", false).unwrap();
    check("after finish");
    let blob = items.raw(&ItemId::blob()).expect("the blob");
    assert!(
        !blob.contains(ITEM_SERVICE),
        "the outside item entered the blob"
    );
    assert!(
        items.raw(&ItemId::new(OWNER_VAULT, "GH_PAT")).is_none(),
        "the source's per-item item survived finish"
    );
    let token = grant_in(&state, &fx.project(), &["FROM_VAULT", "FROM_ITEM"]);
    assert_eq!(value_of(&state, &token, "FROM_VAULT"), OWNER_VALUE);
    assert_eq!(value_of(&state, &token, "FROM_ITEM"), ITEM_VALUE);
}

/// Why: #11786 — after `migrate`, a corrupt blob fails `secrets.resolve`
/// closed even though the migration backup exists: no key reads its backup
/// value, no record names a fallback, and no value reaches the log.
/// Test: itself.
#[test]
fn resolve_with_a_corrupt_blob_fails_closed_despite_the_backup() {
    let fx = fixture();
    let (items, state, token) = blob_state(&fx);
    step(&state, "migrate", false).unwrap();
    assert!(
        items.raw(&ItemId::backup()).is_some(),
        "migrate left no backup"
    );
    items.put_raw(&ItemId::blob(), "{\"format\":");
    for name in KEYS {
        let got = resolve_in(&state, &token, name);
        assert!(got.is_err(), "{name}: a corrupt blob served {got:?}");
    }
    assert!(records(&fx).iter().all(|r| r.blob_fallback.is_none()));
    let log = std::fs::read_to_string(&fx.settings.audit_log).unwrap();
    assert!(!log.contains(SENTINEL_VALUE));
    assert_eq!(items.raw(&ItemId::blob()).as_deref(), Some("{\"format\":"));
}

/// Why: #11786 M2 — an `AgentDeny` written while unlock reads the blob (a
/// Keychain prompt can hold that read for 20 s) must be honoured under the
/// grant. Before the fix the grant held the pre-deny snapshot and answered
/// "no deny" from memory.
/// What: a read hook writes the deny inside the unlock's blob read; after
/// unlock the grant holds the blob and reports the deny.
/// Test: itself.
#[test]
fn deny_written_during_the_unlock_read_is_honoured_under_the_grant() {
    let fx = fixture();
    let (items, state, _) = blob_state(&fx);
    step(&state, "migrate", false).unwrap();
    let keychain = state.open(&BackendId::keychain()).unwrap();
    let writer = Arc::clone(&keychain);
    *items.read_hook.lock().unwrap() = Some(ReadHook(
        ItemId::blob(),
        Box::new(move || {
            writer
                .set_control_item(
                    ControlItem::AgentDeny,
                    &vault(PROJECT_VAULT),
                    Some(&key(KEYS[0])),
                    true,
                )
                .unwrap();
        }),
    ));
    let answer = unlock::unlock(&state, caller(), json!({"project": "ignored"})).unwrap();
    assert!(
        items.read_hook.lock().unwrap().is_none(),
        "the deny was not written inside the read"
    );
    assert_eq!(answer["blob_held"], true);
    let denied = keychain
        .control_item(
            ControlItem::AgentDeny,
            &vault(PROJECT_VAULT),
            Some(&key(KEYS[0])),
        )
        .unwrap();
    assert!(
        denied,
        "the grant answered no deny over a deny just written"
    );
}

/// A read hook on the blob that toggles the deny on [`KEYS`]`[0]`, then
/// arms itself again `rearm` more times.
fn toggling_deny(items: &Arc<MemItems>, writer: Arc<dyn SecretBackend>, rearm: usize) -> ReadHook {
    let again = Arc::clone(items);
    ReadHook(
        ItemId::blob(),
        Box::new(move || {
            let deny = (ControlItem::AgentDeny, vault(PROJECT_VAULT), key(KEYS[0]));
            let on = !writer.control_item(deny.0, &deny.1, Some(&deny.2)).unwrap();
            writer
                .set_control_item(deny.0, &deny.1, Some(&deny.2), on)
                .unwrap();
            if rearm > 0 {
                let next = toggling_deny(&again, Arc::clone(&writer), rearm - 1);
                *again.read_hook.lock().unwrap() = Some(next);
            }
        }),
    )
}

/// Why: #11786 fix round — when a write lands during both unlock reads,
/// unlock fails closed: an error, no held blob and no live grant. A variant
/// that held the second stale snapshot fails every assertion.
/// Test: itself.
#[test]
fn writes_during_both_unlock_reads_open_no_grant() {
    let fx = fixture();
    let (items, state, _) = blob_state(&fx);
    step(&state, "migrate", false).unwrap();
    let keychain = state.open(&BackendId::keychain()).unwrap();
    *items.read_hook.lock().unwrap() = Some(toggling_deny(&items, keychain, 1));
    let refused = unlock::unlock(&state, caller(), json!({"project": "ignored"}));
    assert!(
        items.read_hook.lock().unwrap().is_none(),
        "a read ran without its write"
    );
    assert_eq!(refused, Err(ErrorKind::Internal));
    assert!(!state.cache.grant().holds_blob(), "a stale blob is held");
    assert_eq!(state.cache.grant().check(), Status::Off);
}

/// Why: #11786 fix round — a Keychain write in flight when unlock starts
/// (a prompt can hold it 20 s) is waited for; it never costs a read
/// attempt or fails the unlock at once.
/// What: a write stays open while unlock starts; another thread ends it a
/// little later, and unlock then holds the blob. The delay only makes the
/// wait likely; the result is the same if the write ends first.
/// Test: itself.
#[test]
fn unlock_waits_for_a_write_in_flight_then_holds() {
    let fx = fixture();
    let (_items, state, _) = blob_state(&fx);
    step(&state, "migrate", false).unwrap();
    let cache = Arc::clone(&state.cache);
    assert_eq!(cache.grant().held_begin(&ItemId::blob()), None);
    let finisher = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(100));
        cache.grant().held_done();
    });
    let answer = unlock::unlock(&state, caller(), json!({"project": "ignored"}));
    finisher.join().unwrap();
    assert_eq!(answer.unwrap()["blob_held"], true);
    assert!(state.cache.grant().holds_blob());
}

/// Why: #11786 fix round — a write that panics must still end its
/// in-flight count, or every later unlock waits out the deadline and
/// fails until the server restarts.
/// What: a read hook panics inside a `set` (the blob write rereads the
/// blob); afterwards no write is in flight.
/// Test: itself.
#[test]
fn held_write_that_panics_ends_its_in_flight_count() {
    let fx = fixture();
    let (items, state, _) = blob_state(&fx);
    step(&state, "migrate", false).unwrap();
    let keychain = state.open(&BackendId::keychain()).unwrap();
    *items.read_hook.lock().unwrap() = Some(ReadHook(
        ItemId::blob(),
        Box::new(|| panic!("injected panic inside a Keychain write")),
    ));
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        keychain.set(
            &vault(PROJECT_VAULT),
            &key(KEYS[0]),
            &SecretValue::new("v2"),
        )
    }));
    assert!(panicked.is_err(), "the write did not panic");
    assert!(
        state
            .cache
            .grant()
            .drained_mark(std::time::Duration::ZERO)
            .is_some(),
        "a panicked write left the in-flight count raised"
    );
}

/// Why: #11786 fix round — unlock waited the full Keychain timeout for a
/// write in flight, past the request deadline. The router then answered
/// `deadline_exceeded`, and a write landing later let the body hold the
/// blob: a live grant behind a failed reply.
/// What: unlock runs through the router's `run_blocking` with a short
/// deadline while a write stays open past it. The reply is
/// `keychain_access_prompt`; the write then ends, the body's permit comes
/// back, and the grant is `Off`.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unlock_past_its_deadline_answers_the_prompt_and_opens_no_grant() {
    let fx = fixture();
    let (_items, state, _) = blob_state(&fx);
    step(&state, "migrate", false).unwrap();
    let state = Arc::new(state);
    let grant = || state.cache.grant();
    assert_eq!(grant().held_begin(&ItemId::blob()), None);
    let admission = Arc::new(tokio::sync::Semaphore::new(1));
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(300);
    let answer = crate::server::router::run_blocking(
        Arc::clone(&state),
        Arc::clone(&admission),
        deadline,
        unlock::unlock,
        caller(),
        json!({"project": "ignored"}),
    )
    .await;
    assert_eq!(answer, Err(ErrorKind::KeychainAccessPrompt));
    grant().held_done();
    // The body holds the one permit until it returns.
    let permit = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        admission.acquire_owned(),
    )
    .await;
    assert!(permit.is_ok(), "the unlock body never returned");
    assert_eq!(
        grant().check(),
        Status::Off,
        "a grant opened after the reply"
    );
    assert!(!grant().holds_blob());
}

/// Why: #12479 AC2 — a Keychain prompt left open past `READ_DEADLINE` plus
/// `BODY_GRACE` (17 s) made the router answer `deadline_exceeded` while the
/// migrate body kept waiting, and the 60 s idle exit then abandoned it,
/// possibly between a re-pin's delete and its add.
/// What: under a paused clock, a signed migrate runs through the router's
/// `run_blocking` with the real `secrets.migrate` deadline while the blob
/// read is held open 25 s. The request is still waiting, the server defers
/// its idle exit, and once the prompt is answered the reply carries the
/// re-pin and the blob trusts the designated requirement. With the old
/// 15 s deadline the request has already failed at the 25 s mark.
/// It does not exercise the per-call bound in `migrate_bounds`: that waits
/// on the real clock, and here the read is held only milliseconds of real
/// time (#12479). `migrate_blob_read_held_25s_still_saves_its_approval`
/// covers it.
/// Test: itself.
#[tokio::test(start_paused = true)]
async fn migrate_held_past_the_old_bound_still_saves_and_defers_idle_exit() {
    use crate::server::deadline::request_deadline;
    use crate::store::mem_items::FakeCaller;
    const DR: &str = "identifier \"com.trusty.trusty-secrets\" and anchor apple generic";

    let fx = fixture();
    let (items, state, _) = blob_state(&fx);
    step(&state, "migrate", false).unwrap();
    items.act_as(FakeCaller::Signed(DR.to_owned()));
    let (entered, held) = std::sync::mpsc::channel::<()>();
    let (answer_prompt, prompt) = std::sync::mpsc::channel::<()>();
    *items.read_hook.lock().unwrap() = Some(ReadHook(
        ItemId::blob(),
        Box::new(move || {
            entered.send(()).ok();
            prompt.recv().ok();
        }),
    ));
    let state = Arc::new(state);
    let deadline = std::time::Instant::now() + request_deadline(method::MIGRATE);
    let call = tokio::spawn(crate::server::router::run_blocking(
        Arc::clone(&state),
        Arc::new(tokio::sync::Semaphore::new(1)),
        deadline,
        migrate::migrate,
        caller(),
        json!({"project": "ignored", "step": "migrate", "dry_run": false}),
    ));
    while held.try_recv().is_err() {
        tokio::task::yield_now().await;
        std::thread::sleep(std::time::Duration::from_millis(1));
    }

    tokio::time::advance(std::time::Duration::from_secs(25)).await;
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert!(
        !call.is_finished(),
        "the request gave up while the prompt was open"
    );
    assert!(migrate::keeps_serving(&state), "the server would idle-exit");

    answer_prompt.send(()).unwrap();
    let answer = call.await.unwrap().unwrap();
    // #12479: the blob only; a backup is never re-pinned.
    assert_eq!(answer["repinned"], 1, "{answer}");
    assert_eq!(items.trusted_by(&ItemId::blob()).as_deref(), Some(DR));
    assert!(!migrate::keeps_serving(&state));
}

/// Why: #12479 AC2 — a person may take longer than the 20 s per-call
/// cut-off (`KEYCHAIN_CALL_TIMEOUT`) to answer a migrate Keychain prompt.
/// The virtual-time test above cannot see that cut-off: `migrate_bounds`
/// waits on a real `recv_timeout`, so this one holds the blob read 25 real
/// seconds under the real `secrets.migrate` deadline.
/// What: once answered, the re-pin is saved and the blob trusts the DR.
/// Test: itself.
#[test]
fn migrate_blob_read_held_25s_still_saves_its_approval() {
    use crate::server::deadline::request_deadline;
    use crate::store::deadline::within;
    use crate::store::mem_items::FakeCaller;
    use std::time::{Duration, Instant};
    const DR: &str = "identifier \"com.trusty.trusty-secrets\" and anchor apple generic";

    let fx = fixture();
    let (items, state, _) = blob_state(&fx);
    step(&state, "migrate", false).unwrap();
    items.act_as(FakeCaller::Signed(DR.to_owned()));
    // #12479: the prompt stays open 25 s, past the 20 s per-call cut-off.
    *items.read_hook.lock().unwrap() = Some(ReadHook(
        ItemId::blob(),
        Box::new(|| std::thread::sleep(Duration::from_secs(25))),
    ));
    let started = Instant::now();
    let answer = within(started + request_deadline(method::MIGRATE), || {
        step(&state, "migrate", false)
    });
    let took = started.elapsed();
    let answer = answer.unwrap_or_else(|e| panic!("migrate gave up after {took:?}: {e:?}"));
    assert!(took >= Duration::from_secs(25), "no 25 s hold: {took:?}");
    // #12479: the blob only; a backup is never re-pinned.
    assert_eq!(answer["repinned"], 1, "{answer}");
    assert_eq!(items.trusted_by(&ItemId::blob()).as_deref(), Some(DR));
}

/// Why: #12479 — migrate's reads now wait the whole migrate deadline; a
/// non-migrate read (unlock's blob read) must still give up at the 20 s
/// `KEYCHAIN_CALL_TIMEOUT`, even under a deadline as long as migrate's.
/// What: `unlock::keychain_wait` under a 300 s deadline is the cut-off.
/// Test: itself.
#[test]
fn unlock_read_keeps_the_20s_cut_off_under_a_long_deadline() {
    use crate::server::deadline::request_deadline;
    use crate::store::KEYCHAIN_CALL_TIMEOUT;
    use crate::store::deadline::within;

    let long = std::time::Instant::now() + request_deadline(method::MIGRATE);
    assert_eq!(within(long, unlock::keychain_wait), KEYCHAIN_CALL_TIMEOUT);
}

/// Why: #12479 HIGH 1 — the unlock read took no lock, so between a
/// re-pin's delete and its add it found no blob and answered `Ok(false)`,
/// opening a grant with no blob held. The add is slowed (`write_delay`) and
/// unlock runs inside the window: it must wait and hold the blob. The
/// pre-fix unlock answered `blob_held: false`.
/// Test: itself.
#[test]
fn unlock_during_a_repin_window_holds_the_blob() {
    use crate::store::mem_items::FakeCaller;
    use std::time::{Duration, Instant};
    const DR: &str = "identifier \"com.trusty.trusty-secrets\" and anchor apple generic";

    let fx = fixture();
    let (items, state, _) = blob_state(&fx);
    step(&state, "migrate", false).unwrap();
    items.act_as(FakeCaller::Signed(DR.to_owned()));
    *items.write_delay.lock().unwrap() = Some(Duration::from_millis(400));

    std::thread::scope(|s| {
        let repin = s.spawn(|| step(&state, "migrate", false));
        let start = Instant::now();
        while items.raw(&ItemId::blob()).is_some() {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "no re-pin window"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        let answer = unlock::unlock(&state, caller(), json!({"project": "ignored"})).unwrap();
        assert_eq!(answer["blob_held"], true, "{answer}");
        let repinned = repin.join().unwrap().unwrap();
        // #12479: the blob only; a backup is never re-pinned.
        assert_eq!(repinned["repinned"], 1, "{repinned}");
    });
}

/// How long a #12590 test deadline runs.
const SHORT: std::time::Duration = std::time::Duration::from_millis(300);
/// How long a held Keychain call stays held (#12590).
const HOLD: std::time::Duration = std::time::Duration::from_secs(3);

/// The `secrets.migrate` records written so far.
fn migrate_records(fx: &Fixture) -> Vec<crate::server::audit::AuditRecord> {
    records(fx)
        .into_iter()
        .filter(|r| r.method == AuditMethod::Migrate)
        .collect()
}

/// The first legacy item `secrets.migrate` reads in [`blob_state`].
fn first_legacy() -> ItemId {
    let keys: Vec<SecretKey> = KEYS.iter().map(|name| key(name)).collect();
    crate::store::blob_migrate::legacy_items(&[(vault(PROJECT_VAULT), keys)])[0].clone()
}

/// How many calls other than reads the fake has logged.
fn non_reads(items: &MemItems) -> usize {
    let calls = items.calls.lock().unwrap();
    calls.iter().filter(|(op, _)| *op != "read").count()
}

/// How many reads of `id` the fake has logged.
fn reads_of(items: &MemItems, id: &ItemId) -> usize {
    let calls = items.calls.lock().unwrap();
    calls
        .iter()
        .filter(|(op, item)| *op == "read" && item == id)
        .count()
}

/// Wait until no migrate body runs, at most 30 s.
async fn body_ended(state: &State) {
    let start = std::time::Instant::now();
    while migrate::keeps_serving(state) {
        assert!(
            start.elapsed() < std::time::Duration::from_secs(30),
            "the migrate body never ended"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

/// Why: #12590 AC1 + AC2 — a migrate whose Keychain read waits on a prompt
/// nobody answers ran until the router's deadline, which answered
/// `deadline_exceeded` and wrote no record; the body wrote one only when the
/// prompt ended, after the reply. Through the router with a short deadline,
/// dry run and real, the reply must come before the router gives up, name
/// the step it waited on, and leave exactly one record naming that step;
/// the read ending later adds none and writes nothing to the Keychain.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn timed_out_migrate_writes_one_record_naming_the_step() {
    for dry_run in [true, false] {
        let fx = fixture();
        let (items, state, _) = blob_state(&fx);
        // The seeding wrote; only the migrate's own calls count.
        let seeded = non_reads(&items);
        let released = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let done = Arc::clone(&released);
        *items.read_hook.lock().unwrap() = Some(ReadHook(
            first_legacy(),
            Box::new(move || {
                std::thread::sleep(HOLD);
                done.store(true, std::sync::atomic::Ordering::SeqCst);
            }),
        ));
        let state = Arc::new(state);
        let started = std::time::Instant::now();
        let (answer, note) = crate::server::router::run_blocking_noted(
            Arc::clone(&state),
            Arc::new(tokio::sync::Semaphore::new(1)),
            started + SHORT,
            migrate::migrate,
            caller(),
            json!({"project": "ignored", "step": "migrate", "dry_run": dry_run}),
        )
        .await;
        let took = started.elapsed();
        assert_eq!(
            answer,
            Err(ErrorKind::KeychainAccessPrompt),
            "dry_run={dry_run}"
        );
        assert!(
            took < SHORT + crate::server::deadline::BODY_GRACE,
            "dry_run={dry_run}: the router gave up first ({took:?})"
        );
        let reply = ErrorKind::KeychainAccessPrompt.to_rpc_noted(method::MIGRATE, note.as_ref());
        assert!(
            reply.message.contains("reading legacy item 1 of "),
            "the reply names no step: {}",
            reply.message
        );
        let at_reply = migrate_records(&fx);
        assert_eq!(at_reply.len(), 1, "dry_run={dry_run}: {at_reply:?}");
        let failure = at_reply[0]
            .migration
            .as_ref()
            .and_then(|m| m.failure.clone())
            .unwrap_or_default();
        assert!(
            failure.contains("reading legacy item 1 of ")
                && failure.contains("a Keychain read did not answer"),
            "{failure}"
        );
        // #12590: the held read ends; a late body must add nothing.
        while !released.load(std::sync::atomic::Ordering::SeqCst) {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        body_ended(&state).await;
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert_eq!(migrate_records(&fx).len(), 1, "a late body added a record");
        assert_eq!(
            non_reads(&items),
            seeded,
            "dry_run={dry_run}: a timed-out migrate wrote"
        );
    }
}

/// Why: #12590 AC1 + AC2 — a second migrate while a first one holds the
/// blob's write lock waited, unbounded, for that lock. It must fail by its
/// own deadline with exactly one record naming the lock wait, while the
/// first migrate still finishes with its own record. The pre-fix second
/// call waited until the first ended, then succeeded.
/// Test: itself.
#[test]
fn second_migrate_while_the_write_lock_is_held_fails_with_one_record() {
    use crate::store::deadline::within;
    use std::time::{Duration, Instant};

    let fx = fixture();
    let (items, state, _) = blob_state(&fx);
    // The seeding read the marker too; wait for the migrate's own read.
    let before = reads_of(&items, &first_legacy());
    *items.read_hook.lock().unwrap() = Some(ReadHook(
        first_legacy(),
        Box::new(|| std::thread::sleep(Duration::from_millis(1500))),
    ));
    std::thread::scope(|s| {
        let first = s.spawn(|| {
            within(Instant::now() + Duration::from_secs(20), || {
                step(&state, "migrate", true)
            })
        });
        let start = Instant::now();
        while reads_of(&items, &first_legacy()) == before {
            assert!(start.elapsed() < Duration::from_secs(10), "no first read");
            std::thread::sleep(Duration::from_millis(1));
        }
        let started = Instant::now();
        let second = within(started + SHORT, || step(&state, "migrate", true));
        let took = started.elapsed();
        assert_eq!(second, Err(ErrorKind::KeychainAccessPrompt));
        assert!(took < SHORT + Duration::from_millis(1500), "took {took:?}");
        let first = first.join().unwrap();
        assert!(first.is_ok(), "{first:?}: {:?}", migrate_records(&fx));
    });
    let all = migrate_records(&fx);
    assert_eq!(all.len(), 2, "{all:?}");
    let failures: Vec<String> = all
        .iter()
        .filter_map(|r| r.migration.as_ref().and_then(|m| m.failure.clone()))
        .collect();
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert!(
        failures[0].contains("waiting for the store write lock"),
        "{}",
        failures[0]
    );
}

/// Why: #12590 AC2 — a body stuck in a Keychain write (which is never
/// abandoned mid-call) outlived the router, which answered with no record;
/// the body then finished the migration after the reply. The handler must
/// answer by the deadline with one record naming the write, and the late
/// body must neither add a record nor leave a blob or a backup.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn migrate_stuck_in_a_write_answers_once_and_leaves_no_blob() {
    let fx = fixture();
    let (items, state, _) = blob_state(&fx);
    *items.write_delay.lock().unwrap() = Some(std::time::Duration::from_millis(1500));
    let state = Arc::new(state);
    let started = std::time::Instant::now();
    let answer = crate::server::router::run_blocking(
        Arc::clone(&state),
        Arc::new(tokio::sync::Semaphore::new(1)),
        started + SHORT,
        migrate::migrate,
        caller(),
        json!({"project": "ignored", "step": "migrate", "dry_run": false}),
    )
    .await;
    assert_eq!(answer, Err(ErrorKind::DeadlineExceeded));
    let at_reply = migrate_records(&fx);
    assert_eq!(at_reply.len(), 1, "{at_reply:?}");
    let failure = at_reply[0]
        .migration
        .as_ref()
        .and_then(|m| m.failure.clone())
        .unwrap_or_default();
    assert!(
        failure.contains("writing the migration backup"),
        "{failure}"
    );
    body_ended(&state).await;
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(migrate_records(&fx).len(), 1, "a late body added a record");
    assert!(
        items.raw(&ItemId::blob()).is_none(),
        "a late body wrote the blob"
    );
    assert!(
        items.raw(&ItemId::backup()).is_none(),
        "a late backup was kept"
    );
}

/// How many deletes the fake has logged.
fn deletes(items: &MemItems) -> usize {
    let calls = items.calls.lock().unwrap();
    calls.iter().filter(|(op, _)| *op == "delete").count()
}

/// Why: #12590 — `finish` checked the deadline once, before its delete
/// loop. A body held in one delete past the reply was recorded as late and
/// answered `deadline_exceeded`, then went on deleting every later legacy
/// item. The reply and the one record must name the step and how far it
/// got, and once the held delete ends no further delete may start. The
/// pre-fix body deleted every legacy item after the reply.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn finish_stuck_in_a_delete_answers_once_and_deletes_no_more() {
    let fx = fixture();
    let (items, state, _) = blob_state(&fx);
    step(&state, "migrate", false).unwrap();
    let before = deletes(&items);
    let released = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let done = Arc::clone(&released);
    *items.change_hook.lock().unwrap() = Some(ReadHook(
        first_legacy(),
        Box::new(move || {
            std::thread::sleep(HOLD);
            done.store(true, std::sync::atomic::Ordering::SeqCst);
        }),
    ));
    let state = Arc::new(state);
    let (answer, note) = crate::server::router::run_blocking_noted(
        Arc::clone(&state),
        Arc::new(tokio::sync::Semaphore::new(1)),
        std::time::Instant::now() + SHORT,
        migrate::migrate,
        caller(),
        json!({"project": "ignored", "step": "finish", "dry_run": false}),
    )
    .await;
    assert_eq!(answer, Err(ErrorKind::DeadlineExceeded));
    let want = "deleting the old per-item items, 0 of ";
    let reply = ErrorKind::DeadlineExceeded.to_rpc_noted(method::MIGRATE, note.as_ref());
    assert!(reply.message.contains(want), "{}", reply.message);
    let finishes: Vec<_> = migrate_records(&fx)
        .into_iter()
        .filter_map(|r| r.migration)
        .filter(|m| m.step == crate::api::methods::MigrateStep::Finish)
        .collect();
    assert_eq!(finishes.len(), 1, "{finishes:?}");
    let failure = finishes[0].failure.clone().unwrap_or_default();
    assert!(failure.contains(want), "{failure}");
    // #12590: the held delete ends; the body must start no other.
    while !released.load(std::sync::atomic::Ordering::SeqCst) {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    body_ended(&state).await;
    assert_eq!(
        deletes(&items) - before,
        1,
        "a delete started after the deadline"
    );
    assert_eq!(migrate_records(&fx).len(), 2, "a late body added a record");
}
