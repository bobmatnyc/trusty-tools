//! Tests for [`TimeLimited`]: a backend call that never returns becomes
//! [`SecretsError::Timeout`] within the limit (#7524 P2-L7).
//!
//! Test: itself.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, mpsc};
use std::time::Instant;

use tempfile::TempDir;

use super::*;
use crate::store::{MemoryBackend, NamesIndex, SecretStore};

/// The limit under test; the default is far too long for a unit test.
const LIMIT: Duration = Duration::from_millis(200);

/// How much later than [`LIMIT`] a call may return and still pass.
const MARGIN: Duration = Duration::from_secs(3);

fn names() -> (VaultName, SecretKey) {
    (
        VaultName::new("trusty/acme/web").unwrap(),
        SecretKey::new("API_KEY").unwrap(),
    )
}

/// A backend whose every call blocks forever, as a Keychain call does while
/// its access prompt stays open.
#[derive(Debug, Default)]
struct Hangs {
    calls: AtomicUsize,
    /// #11786: answer the `keychain` id instead of `hangs`.
    keychain: bool,
}

impl Hangs {
    fn hang(&self) -> ! {
        self.calls.fetch_add(1, Ordering::SeqCst);
        loop {
            std::thread::park();
        }
    }
}

impl SecretBackend for Hangs {
    fn id(&self) -> BackendId {
        if self.keychain {
            return BackendId::keychain();
        }
        BackendId::from_static("hangs")
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::READ | Capabilities::WRITE
    }

    fn get(&self, _: &VaultName, _: &SecretKey) -> Result<Option<SecretValue>, SecretsError> {
        self.hang()
    }

    fn set(&self, _: &VaultName, _: &SecretKey, _: &SecretValue) -> Result<(), SecretsError> {
        self.hang()
    }

    fn delete(&self, _: &VaultName, _: &SecretKey) -> Result<bool, SecretsError> {
        self.hang()
    }

    fn list_names(&self, _: &VaultName) -> Result<Vec<SecretKey>, SecretsError> {
        self.hang()
    }

    fn holds_agent_controls(&self) -> bool {
        true
    }

    fn control_item(
        &self,
        _: ControlItem,
        _: &VaultName,
        _: Option<&SecretKey>,
    ) -> Result<bool, SecretsError> {
        self.hang()
    }

    fn set_control_item(
        &self,
        _: ControlItem,
        _: &VaultName,
        _: Option<&SecretKey>,
        _: bool,
    ) -> Result<(), SecretsError> {
        self.hang()
    }
}

/// Run `f` on a watchdog thread. Panics, rather than hanging the suite, if
/// it has not returned within [`LIMIT`] plus [`MARGIN`].
fn returns_in_time<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> (T, Duration) {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let started = Instant::now();
        let out = f();
        let _ = tx.send((out, started.elapsed()));
    });
    let bound = LIMIT + MARGIN;
    rx.recv_timeout(bound)
        .unwrap_or_else(|_| panic!("the backend call did not return within {bound:?}: it hangs"))
}

type Op = fn(&TimeLimited, &VaultName, &SecretKey) -> Result<(), SecretsError>;

/// Every [`SecretBackend`] call, by the operation name its timeout carries.
const OPS: [(&str, Op); 7] = [
    ("get", |b, v, k| b.get(v, k).map(drop)),
    ("set", |b, v, k| {
        b.set(v, k, &SecretValue::new("sk-fake-7524"))
    }),
    ("delete", |b, v, k| b.delete(v, k).map(drop)),
    ("list_names", |b, v, _| b.list_names(v).map(drop)),
    ("control_item", |b, v, k| {
        b.control_item(ControlItem::AgentDeny, v, Some(k)).map(drop)
    }),
    ("set_control_item", |b, v, k| {
        b.set_control_item(ControlItem::AgentDeny, v, Some(k), true)
    }),
    ("set_control_item", |b, v, k| {
        b.set_control_item(ControlItem::AgentDeny, v, Some(k), false)
    }),
];

/// Why: #7524 P2-L7 — a Keychain call blocked on an unanswered prompt held
/// its caller forever. A read that timed out must not read as a miss, and a
/// write or delete must not report success.
/// What: each operation over a backend that never returns comes back within
/// the limit plus a margin, as `Timeout` naming that operation, the backend,
/// the vault and the key. Without the limit the watchdog fails the test.
/// Test: itself.
#[test]
fn time_limited_call_that_never_returns_times_out_on_every_operation() {
    let (vault, key) = names();
    let hangs = Arc::new(Hangs::default());
    for (name, op) in OPS {
        // A fresh wrapper per operation: the abandoned call before it would
        // otherwise make this one fail fast without waiting.
        let limited = TimeLimited::new(Arc::clone(&hangs) as Arc<dyn SecretBackend>, LIMIT);
        let (b, v, k) = (limited, vault.clone(), key.clone());
        let (result, took) = returns_in_time(move || op(&b, &v, &k));
        match result {
            Err(SecretsError::Timeout {
                backend,
                operation,
                vault,
                key,
                waited,
            }) => {
                assert_eq!(operation, name);
                assert_eq!(backend, "hangs");
                assert_eq!(vault, "trusty/acme/web");
                let expected_key = if name == "list_names" {
                    "(none)"
                } else {
                    "API_KEY"
                };
                assert_eq!(key, expected_key);
                assert_eq!(waited, LIMIT);
            }
            other => panic!("{name}: expected Timeout, got {other:?}"),
        }
        assert!(took >= LIMIT, "{name} returned before its limit: {took:?}");
    }
    assert_eq!(hangs.calls.load(Ordering::SeqCst), OPS.len());
}

/// Why: #7524 P2-L7 — `list` and `set` read the vault's deny-migration
/// marker first (#10386), so both reach the hang through the store.
/// What: a store over the never-returning backend fails `list` and `set`
/// with `Timeout`, and the timed-out `set` leaves no index row.
/// Test: itself.
#[test]
fn time_limited_store_list_and_set_time_out_and_set_leaves_no_row() {
    let (vault, key) = names();
    let tmp = TempDir::new().unwrap();
    let index = || NamesIndex::at(tmp.path().join("index"));
    let seeded = SecretStore::new(Arc::new(MemoryBackend::new()), index());
    seeded
        .set(&vault, &key, &SecretValue::new("sk-fake-7524"))
        .unwrap();

    let hangs: Arc<dyn SecretBackend> = Arc::new(Hangs::default());
    let store = SecretStore::new(Arc::new(TimeLimited::new(hangs, LIMIT)), index());
    let (v, fresh) = (vault.clone(), SecretKey::new("NEW_KEY").unwrap());
    let ((listed, set), _) = returns_in_time(move || {
        let listed = store.list(&v).map(drop);
        let set = store.set(&v, &fresh, &SecretValue::new("sk-fake-7524"));
        (listed, set.map(drop))
    });
    assert!(
        matches!(
            listed,
            Err(SecretsError::Timeout {
                operation: "control_item",
                ..
            })
        ),
        "{listed:?}"
    );
    // The marker read comes first, so that call times out (or fails fast).
    assert!(
        matches!(
            set,
            Err(SecretsError::Timeout {
                operation: "control_item",
                ..
            })
        ),
        "{set:?}"
    );
    let rows = index().list(&vault).unwrap();
    assert_eq!(rows.len(), 1, "a timed-out set wrote an index row");
    assert_eq!(rows[0].name, key);
}

/// Why: the limit must not change what a call that returns in time reports.
/// What: values, misses, delete results, flags and errors pass through
/// unchanged.
/// Test: itself.
#[test]
fn time_limited_call_passes_results_and_errors_through() {
    let (vault, key) = names();
    let limited = TimeLimited::new(Arc::new(MemoryBackend::new()), MARGIN);
    assert_eq!(limited.id().as_str(), "memory");
    assert!(limited.get(&vault, &key).unwrap().is_none());
    limited
        .set(&vault, &key, &SecretValue::new("sk-fake-7524"))
        .unwrap();
    assert_eq!(
        limited.get(&vault, &key).unwrap().unwrap().expose(),
        "sk-fake-7524"
    );
    assert!(limited.holds_agent_controls());
    limited
        .set_control_item(ControlItem::AgentDeny, &vault, Some(&key), true)
        .unwrap();
    assert!(
        limited
            .control_item(ControlItem::AgentDeny, &vault, Some(&key))
            .unwrap()
    );
    assert!(limited.delete(&vault, &key).unwrap());
    assert!(!limited.delete(&vault, &key).unwrap());
    let err = limited.list_names(&vault).unwrap_err();
    assert!(
        matches!(
            err,
            SecretsError::Unsupported {
                operation: "list_names",
                ..
            }
        ),
        "{err:?}"
    );
}

/// Why: #7524 P2-M1 and P2-L7 — a call must not start once the server's
/// request deadline has passed, or a write could land after the caller was
/// told the request failed.
/// What: under a deadline that has run out, the call is a `Timeout` and the
/// wrapped backend is never called.
/// Test: itself.
#[test]
#[cfg(any(feature = "server", feature = "cli-backends"))]
fn time_limited_call_is_not_started_after_the_request_deadline() {
    let (vault, key) = names();
    let hangs = Arc::new(Hangs::default());
    let limited = TimeLimited::new(Arc::clone(&hangs) as Arc<dyn SecretBackend>, LIMIT);
    let value = SecretValue::new("sk-fake-7524");
    let (result, _) = returns_in_time(move || {
        crate::store::deadline::within(Instant::now(), || limited.set(&vault, &key, &value))
    });
    assert!(
        matches!(result, Err(SecretsError::Timeout { operation: "set", waited, .. }) if waited.is_zero()),
        "{result:?}"
    );
    assert_eq!(
        hangs.calls.load(Ordering::SeqCst),
        0,
        "the call was started"
    );
}

/// A backend whose first call blocks until [`FirstCallBlocks::release`],
/// then returns or panics. Every later call goes straight to a
/// [`MemoryBackend`].
#[derive(Debug, Default)]
struct FirstCallBlocks {
    released: Mutex<bool>,
    wake: Condvar,
    panic_on_release: bool,
    calls: AtomicUsize,
    store: MemoryBackend,
}

impl FirstCallBlocks {
    fn release(&self) {
        *self.released.lock().unwrap() = true;
        self.wake.notify_all();
    }

    fn enter(&self) {
        if self.calls.fetch_add(1, Ordering::SeqCst) > 0 {
            return;
        }
        let mut released = self.released.lock().unwrap();
        while !*released {
            released = self.wake.wait(released).unwrap();
        }
        drop(released);
        assert!(!self.panic_on_release, "the abandoned call panics");
    }
}

impl SecretBackend for FirstCallBlocks {
    fn id(&self) -> BackendId {
        BackendId::from_static("first-call-blocks")
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::READ | Capabilities::WRITE
    }

    fn get(&self, v: &VaultName, k: &SecretKey) -> Result<Option<SecretValue>, SecretsError> {
        self.enter();
        self.store.get(v, k)
    }

    fn set(&self, v: &VaultName, k: &SecretKey, value: &SecretValue) -> Result<(), SecretsError> {
        self.enter();
        self.store.set(v, k, value)
    }

    fn delete(&self, v: &VaultName, k: &SecretKey) -> Result<bool, SecretsError> {
        self.enter();
        self.store.delete(v, k)
    }

    fn holds_agent_controls(&self) -> bool {
        true
    }

    fn control_item(
        &self,
        item: ControlItem,
        v: &VaultName,
        k: Option<&SecretKey>,
    ) -> Result<bool, SecretsError> {
        self.enter();
        self.store.control_item(item, v, k)
    }

    fn set_control_item(
        &self,
        item: ControlItem,
        v: &VaultName,
        k: Option<&SecretKey>,
        on: bool,
    ) -> Result<(), SecretsError> {
        self.enter();
        self.store.set_control_item(item, v, k, on)
    }
}

/// Why: #7524 P2-L7 fix round — an abandoned write lands outside the index
/// lock, so a timed-out `set(v1)` or `delete` could land after a later
/// successful `set(v2)` on the same item and silently replace it.
/// What: while the abandoned `set` on an item hangs, a `delete` on that item
/// fails at once with `Timeout` and is never started; another key and the
/// same key's flag item still work. Once the abandoned call ends (by
/// returning, or by panicking), the item works again.
/// Test: itself.
#[test]
fn time_limited_item_with_an_abandoned_call_fails_fast_until_that_call_ends() {
    for panic_on_release in [false, true] {
        let (vault, key) = names();
        let other = SecretKey::new("OTHER_KEY").unwrap();
        let value = SecretValue::new("sk-fake-7524");
        let backend = Arc::new(FirstCallBlocks {
            panic_on_release,
            ..FirstCallBlocks::default()
        });
        let limited = TimeLimited::new(Arc::clone(&backend) as Arc<dyn SecretBackend>, LIMIT);

        let (b, v, k, val) = (limited.clone(), vault.clone(), key.clone(), value.clone());
        let (first, _) = returns_in_time(move || b.set(&v, &k, &val));
        assert!(
            matches!(
                first,
                Err(SecretsError::Timeout {
                    operation: "set",
                    ..
                })
            ),
            "{first:?}"
        );

        let (b, v, k) = (limited.clone(), vault.clone(), key.clone());
        let (second, took) = returns_in_time(move || b.delete(&v, &k));
        assert!(
            matches!(
                second,
                Err(SecretsError::Timeout {
                    operation: "delete",
                    ..
                })
            ),
            "a call on an item with an abandoned call must fail fast: {second:?}"
        );
        assert!(took < LIMIT, "the call on the pending item waited {took:?}");
        assert_eq!(backend.calls.load(Ordering::SeqCst), 1, "it was started");

        limited.set(&vault, &other, &value).unwrap();
        assert!(
            !limited
                .control_item(ControlItem::AgentDeny, &vault, Some(&key))
                .unwrap()
        );

        backend.release();
        let until = Instant::now() + MARGIN;
        loop {
            match limited.get(&vault, &key) {
                Ok(_) => break,
                Err(SecretsError::Timeout { .. }) if Instant::now() < until => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                other => panic!("panic_on_release={panic_on_release}: never usable: {other:?}"),
            }
        }
        let newer = SecretValue::new("sk-fake-7524-v2");
        limited.set(&vault, &key, &newer).unwrap();
        let read = limited.get(&vault, &key).unwrap().unwrap();
        assert_eq!(read.expose(), "sk-fake-7524-v2");
    }
}

/// Why: #11429 — a `set` abandoned at the limit that lands once its prompt
/// is approved must still publish its index row, and nothing else may.
/// What: under [`late_write::scoped`], a `set` that times out runs its hook
/// only after the write lands, on the call's thread; a timed-out `set` that
/// then fails (here, panics) and a `set` that returns in time drop the hook
/// unrun. A hook parked for a call that never takes it is dropped too.
/// Test: itself.
#[test]
fn time_limited_set_that_lands_after_its_timeout_runs_its_late_hook() {
    // A hook that reports on `rx` when it runs; a dropped hook disconnects.
    let hook = || -> (LateHook, mpsc::Receiver<()>) {
        let (tx, rx) = mpsc::channel();
        let hook: LateHook = Box::new(move || {
            let _ = tx.send(());
        });
        (hook, rx)
    };
    let (vault, key) = names();
    let value = SecretValue::new("sk-fake-11429");
    for panic_on_release in [false, true] {
        let backend = Arc::new(FirstCallBlocks {
            panic_on_release,
            ..FirstCallBlocks::default()
        });
        let limited = TimeLimited::new(Arc::clone(&backend) as Arc<dyn SecretBackend>, LIMIT);
        let (late, ran) = hook();
        let (b, v, k, val) = (limited.clone(), vault.clone(), key.clone(), value.clone());
        let (first, _) = returns_in_time(move || late_write::scoped(late, || b.set(&v, &k, &val)));
        assert!(
            matches!(
                first,
                Err(SecretsError::Timeout {
                    operation: "set",
                    ..
                })
            ),
            "{first:?}"
        );
        assert_eq!(ran.try_recv(), Err(mpsc::TryRecvError::Empty), "ran early");
        backend.release();
        let want = if panic_on_release {
            Err(mpsc::RecvTimeoutError::Disconnected)
        } else {
            Ok(())
        };
        assert_eq!(ran.recv_timeout(MARGIN), want, "panic={panic_on_release}");
    }

    let in_time = TimeLimited::new(Arc::new(MemoryBackend::new()), LIMIT);
    let (late, ran) = hook();
    late_write::scoped(late, || in_time.set(&vault, &key, &value)).unwrap();
    assert_eq!(
        ran.recv_timeout(MARGIN),
        Err(mpsc::RecvTimeoutError::Disconnected),
        "a set that returned in time ran its hook"
    );

    let (late, ran) = hook();
    late_write::scoped(late, || in_time.get(&vault, &key)).unwrap();
    assert_eq!(ran.try_recv(), Err(mpsc::TryRecvError::Disconnected));
    assert!(late_write::take().is_none(), "the hook outlived its scope");
}

/// A backend whose value `set` blocks until the sender [`SetBlocks::new`]
/// returns is dropped, as a Keychain write does while its prompt is open.
/// Every other call answers from memory at once.
#[derive(Debug)]
struct SetBlocks {
    store: MemoryBackend,
    release: Mutex<mpsc::Receiver<()>>,
}

impl SetBlocks {
    fn new() -> (Arc<Self>, mpsc::Sender<()>) {
        let (tx, rx) = mpsc::channel();
        let backend = Self {
            store: MemoryBackend::new(),
            release: Mutex::new(rx),
        };
        (Arc::new(backend), tx)
    }
}

impl SecretBackend for SetBlocks {
    fn id(&self) -> BackendId {
        BackendId::from_static("set-blocks")
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::READ | Capabilities::WRITE
    }

    fn get(&self, v: &VaultName, k: &SecretKey) -> Result<Option<SecretValue>, SecretsError> {
        self.store.get(v, k)
    }

    fn set(&self, v: &VaultName, k: &SecretKey, value: &SecretValue) -> Result<(), SecretsError> {
        if let Ok(rx) = self.release.lock() {
            let _ = rx.recv();
        }
        self.store.set(v, k, value)
    }

    fn delete(&self, v: &VaultName, k: &SecretKey) -> Result<bool, SecretsError> {
        self.store.delete(v, k)
    }

    fn holds_agent_controls(&self) -> bool {
        self.store.holds_agent_controls()
    }

    fn control_item(
        &self,
        item: ControlItem,
        v: &VaultName,
        k: Option<&SecretKey>,
    ) -> Result<bool, SecretsError> {
        self.store.control_item(item, v, k)
    }

    fn set_control_item(
        &self,
        item: ControlItem,
        v: &VaultName,
        k: Option<&SecretKey>,
        on: bool,
    ) -> Result<(), SecretsError> {
        self.store.set_control_item(item, v, k, on)
    }
}

/// The index lock bound in the late-row tests; the default is 10 s.
const LATE_LOCK: Duration = Duration::from_millis(500);

/// A `set` through `configure`'s store that times out on [`SetBlocks`],
/// then lands while another writer holds the vault's index lock for `hold`.
///
/// What: returns the index and the lock holder's thread, which ends when
/// it lets the lock go.
fn late_set_under_held_lock(
    hold: Duration,
    configure: impl FnOnce(SecretStore) -> SecretStore,
) -> (TempDir, NamesIndex, std::thread::JoinHandle<()>) {
    let (vault, key) = names();
    let tmp = TempDir::new().unwrap();
    let index = NamesIndex::at(tmp.path().join("index")).with_lock_timeout(LATE_LOCK);
    let (backend, release) = SetBlocks::new();
    let limited: Arc<dyn SecretBackend> = Arc::new(TimeLimited::new(backend, LIMIT));
    let store = configure(SecretStore::new(limited, index.clone()));
    let (set, _) = returns_in_time(move || {
        store
            .set(&vault, &key, &SecretValue::new("sk-fake-11429"))
            .map(drop)
    });
    assert!(
        matches!(
            set,
            Err(SecretsError::Timeout {
                operation: "set",
                ..
            })
        ),
        "{set:?}"
    );
    let path = index.path_for(&names().0);
    let (held_tx, held_rx) = mpsc::channel();
    let holder = std::thread::spawn(move || {
        crate::store::platform::with_exclusive_lock(&path, MARGIN, || {
            let _ = held_tx.send(());
            std::thread::sleep(hold);
            Ok(())
        })
        .unwrap();
    });
    held_rx
        .recv_timeout(MARGIN)
        .expect("the lock holder started");
    // The prompt is approved: the abandoned write lands under the held lock.
    drop(release);
    (tmp, index, holder)
}

/// Why: #11429 — a `set` holds its vault's index lock across its Keychain
/// call; a late row that waited once for that lock was lost behind it.
/// What: the lock is held 1.5 lock bounds after the write lands; the late
/// row waits past one bound and lands once the lock frees, within the
/// test's margin.
/// Red before the fix: one wait of the bound, then the row was dropped.
/// Test: itself.
#[test]
fn late_row_retries_past_a_held_index_lock() {
    let (vault, key) = names();
    let (_tmp, index, holder) = late_set_under_held_lock(LATE_LOCK * 3 / 2, |s| s);
    let until = Instant::now() + MARGIN;
    while index.get(&vault, &key).unwrap().is_none() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
    holder.join().unwrap();
    let row = index.get(&vault, &key).unwrap();
    let row = row.expect("the late row landed once the lock was free");
    assert_eq!(row.length, "sk-fake-11429".len());
}

/// Why: #11429 — a late row that still could not be written was on stderr
/// only, while the reply had told the user to verify with `list`.
/// What: the lock is held past every late-row wait; the store's late-row
/// audit gets the vault, the key and the `LockTimeout`, and no row lands.
/// Test: itself.
#[test]
fn late_row_records_a_permanent_index_lock_failure() {
    let (vault, key) = names();
    let (tx, rx) = mpsc::channel();
    let audit: late_write::LateRowAudit =
        Arc::new(move |v: &VaultName, k: &SecretKey, e: SecretsError| {
            let _ = tx.send((v.clone(), k.clone(), e));
        });
    let hold = LATE_LOCK * (late_write::LATE_ROW_ATTEMPTS + 2);
    let (_tmp, index, holder) =
        late_set_under_held_lock(hold, move |s| s.with_late_row_audit(audit));
    let recorded = rx.recv_timeout(hold + MARGIN);
    holder.join().unwrap();
    let (v, k, e) = recorded.expect("a late row that failed is recorded");
    assert_eq!((v, k), (vault.clone(), key.clone()));
    assert!(matches!(e, SecretsError::LockTimeout { .. }), "{e:?}");
    assert!(index.get(&vault, &key).unwrap().is_none());
}

/// A backend whose every call panics.
#[derive(Debug)]
struct Panics;

impl SecretBackend for Panics {
    fn id(&self) -> BackendId {
        BackendId::from_static("panics")
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::READ | Capabilities::WRITE
    }

    fn get(&self, _: &VaultName, _: &SecretKey) -> Result<Option<SecretValue>, SecretsError> {
        panic!("backend call panicked")
    }

    fn set(&self, _: &VaultName, _: &SecretKey, _: &SecretValue) -> Result<(), SecretsError> {
        panic!("backend call panicked")
    }

    fn delete(&self, _: &VaultName, _: &SecretKey) -> Result<bool, SecretsError> {
        panic!("backend call panicked")
    }
}

/// Why: a call that panics returned nothing, so it is neither a value, a
/// miss nor a success.
/// What: the caller gets a `Backend` failure that says so.
/// Test: itself.
#[test]
fn time_limited_call_that_panics_is_a_backend_failure() {
    let (vault, key) = names();
    let limited = TimeLimited::new(Arc::new(Panics), MARGIN);
    match limited.get(&vault, &key) {
        Err(SecretsError::Backend {
            backend, reason, ..
        }) => {
            assert_eq!(backend, "panics");
            assert!(reason.contains("ended with no result"), "{reason}");
        }
        other => panic!("expected a Backend failure, got {other:?}"),
    }
}

/// Why: #11215 — a `backend_timeout` reply and audit row could not tell a
/// call that waited out its limit from one refused at once for a hung item.
/// What: on the calling thread, a hung call notes its wait (the limit, not
/// an abandoned-item refusal); the next call on that item notes a zero wait
/// and the refusal, and starts no backend call. Both still fail with
/// `Timeout`; neither is a miss or a success.
/// Test: itself.
#[test]
fn time_limited_timeout_notes_its_wait_and_an_abandoned_item_refusal() {
    use crate::store::timeout_note::scoped;
    let (vault, key) = names();
    let backend = Arc::new(Hangs::default());
    let limited = TimeLimited::new(Arc::clone(&backend) as Arc<dyn SecretBackend>, LIMIT);

    let (first, note) = scoped(|| limited.get(&vault, &key));
    assert!(
        matches!(first, Err(SecretsError::Timeout { .. })),
        "{first:?}"
    );
    let note = note.expect("a timed-out call leaves a note");
    assert_eq!(note.backend, "hangs");
    assert_eq!(note.waited, LIMIT);
    assert!(!note.abandoned_item, "{note:?}");

    let (second, note) = scoped(|| limited.get(&vault, &key));
    assert!(
        matches!(second, Err(SecretsError::Timeout { waited, .. }) if waited.is_zero()),
        "{second:?}"
    );
    let note = note.expect("a refused call leaves a note");
    assert!(note.abandoned_item, "{note:?}");
    assert_eq!(note.waited, Duration::ZERO);
    assert_eq!(backend.calls.load(Ordering::SeqCst), 1, "no second thread");
}

/// Why: #11786 — a time-out reply named no Keychain item, so the operator
/// could not tell which item's access prompt waited.
/// What: a Keychain time-out notes the vault as a value item's service and
/// the control item's own service for a control item; a vault-wide call and
/// a backend that is not the Keychain note none.
/// Test: itself.
#[test]
fn time_limited_timeout_names_the_keychain_service_of_the_item() {
    use crate::store::timeout_note::scoped;
    let (vault, key) = names();
    let keychain = Arc::new(Hangs {
        keychain: true,
        ..Hangs::default()
    });
    let limited = TimeLimited::new(keychain as Arc<dyn SecretBackend>, LIMIT);
    let service = |note: Option<super::super::timeout_note::TimeoutNote>| {
        note.expect("a timed-out call leaves a note").service
    };
    let (_, note) = scoped(|| limited.control_item(ControlItem::DenyMigrated, &vault, None));
    assert_eq!(
        service(note).as_deref(),
        Some("trusty-secrets.agents-deny-migrated")
    );
    let (_, note) = scoped(|| limited.get(&vault, &key));
    assert_eq!(service(note).as_deref(), Some("trusty/acme/web"));
    let (_, note) = scoped(|| limited.list_names(&vault));
    assert_eq!(service(note), None);

    let other = TimeLimited::new(Arc::new(Hangs::default()) as Arc<dyn SecretBackend>, LIMIT);
    let (_, note) = scoped(|| other.control_item(ControlItem::DenyMigrated, &vault, None));
    assert_eq!(service(note), None);
}

/// Why: #11786 AC8 — the time-out error text named a control item only by
/// its vault and `(none)`, so a log or doctor row could not say which
/// Keychain item's authorization prompt waited.
/// What: a Keychain control-item read that times out carries the item's
/// service and account in `vault` and `key`, and its text names the service
/// and the authorization prompt; a value read names its vault as the
/// service. Another backend's time-out names no prompt.
/// Red before the fix: the text read `for (none) in trusty/acme/web` and
/// named no prompt.
/// Test: itself.
#[test]
fn time_limited_keychain_control_timeout_text_names_the_item_and_the_prompt() {
    let (vault, key) = names();
    let keychain = Arc::new(Hangs {
        keychain: true,
        ..Hangs::default()
    });
    let limited = TimeLimited::new(keychain as Arc<dyn SecretBackend>, LIMIT);
    let err = limited
        .control_item(ControlItem::DenyMigrated, &vault, None)
        .expect_err("a hung control read times out");
    assert!(
        matches!(
            &err,
            SecretsError::Timeout { vault: service, key: account, .. }
                if service == "trusty-secrets.agents-deny-migrated" && account == "trusty/acme/web"
        ),
        "{err:?}"
    );
    let text = err.to_string();
    assert!(
        text.contains("Keychain item `trusty-secrets.agents-deny-migrated`"),
        "{text}"
    );
    assert!(text.contains("authorization prompt"), "{text}");

    let err = limited
        .get(&vault, &key)
        .expect_err("a hung read times out");
    assert!(
        err.to_string().contains("Keychain item `trusty/acme/web`"),
        "{err}"
    );

    let other = TimeLimited::new(Arc::new(Hangs::default()) as Arc<dyn SecretBackend>, LIMIT);
    let err = other
        .control_item(ControlItem::DenyMigrated, &vault, None)
        .expect_err("a hung control read times out");
    assert!(!err.to_string().contains("authorization prompt"), "{err}");
}
