//! Tests for [`super::dual_set`] (#14103, design §2.3–§2.7): every table
//! row, each stop, the re-checks, a partial write and its retry, an index
//! write that fails after the Keychain write, the agent deny and index
//! checks on rows 3 and 4, two sets of one key at once, the time cap and
//! leak checks.
//!
//! Every store is a fake: [`Fake`] over [`MemoryBackend`], or the fake `op`
//! shim for the time cap. No test reaches a live Keychain, a live `op` or a
//! real secret; every value is a synthetic constant.
//!
//! Test: itself.

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use tempfile::TempDir;

use super::dual_set::{MIRROR_OP_CAP, Row, decide, dual_set, reason_code};
use super::{ControlItem, MemoryBackend, NamesIndex, SecretBackend, SecretStore, StoreWriter};
use crate::api::methods::{SetOutcome, SetResponse, StoreOutcome, reason};
use crate::api::{BackendId, SecretKey, SecretValue, SecretsError, VaultName};
use crate::store::Capabilities;

/// The new value N, a synthetic canary.
const NEW: &str = "sk-dual-canary-14103-NEWVALUE-0123456789";
/// An old value both stores may hold.
const OLD: &str = "sk-dual-canary-14103-OLDVALUE-9876543210";
/// A third value one store may hold.
const OTHER: &str = "sk-dual-canary-14103-OTHERVAL-5555555555";

fn vault() -> VaultName {
    VaultName::new("trusty/acme/web").unwrap()
}

fn key() -> SecretKey {
    SecretKey::new("API_TOKEN").unwrap()
}

fn v(raw: &str) -> SecretValue {
    SecretValue::new(raw)
}

/// A [`MemoryBackend`] under another id that can fail or be changed by an
/// "outside editor" on a chosen read.
#[derive(Debug)]
struct Fake {
    id: BackendId,
    inner: MemoryBackend,
    fail_get: AtomicBool,
    fail_set: AtomicBool,
    fail_delete: AtomicBool,
    // A `set` times out, as a write waiting on an access prompt does.
    time_out_set: AtomicBool,
    // After a stored `set`, this index root becomes 0500, so the index
    // publish that follows fails.
    #[cfg(unix)]
    break_index: Mutex<Option<std::path::PathBuf>>,
    gets: AtomicUsize,
    sets: AtomicUsize,
    // On read number `.0` (1-based), store `.1` first (`None` removes).
    swap: Mutex<Option<(usize, Option<String>)>>,
}

impl Fake {
    fn new(id: &str) -> Arc<Self> {
        Arc::new(Self {
            id: BackendId::new(id).unwrap(),
            inner: MemoryBackend::new(),
            fail_get: AtomicBool::new(false),
            fail_set: AtomicBool::new(false),
            fail_delete: AtomicBool::new(false),
            time_out_set: AtomicBool::new(false),
            #[cfg(unix)]
            break_index: Mutex::new(None),
            gets: AtomicUsize::new(0),
            sets: AtomicUsize::new(0),
            swap: Mutex::new(None),
        })
    }

    fn holding(id: &str, value: Option<&str>) -> Arc<Self> {
        let fake = Self::new(id);
        if let Some(value) = value {
            fake.inner.set(&vault(), &key(), &v(value)).unwrap();
        }
        fake
    }

    fn value(&self) -> Option<String> {
        self.inner
            .get(&vault(), &key())
            .unwrap()
            .map(|v| v.expose().to_string())
    }

    fn swap_on_read(&self, read: usize, to: Option<&str>) {
        *self.swap.lock().unwrap() = Some((read, to.map(str::to_string)));
    }

    fn locked(&self) -> SecretsError {
        SecretsError::BackendLocked {
            backend: self.id.to_string(),
            hint: "fake lock",
        }
    }
}

impl SecretBackend for Fake {
    fn id(&self) -> BackendId {
        self.id.clone()
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities::READ | Capabilities::WRITE
    }
    fn get(&self, vault: &VaultName, key: &SecretKey) -> Result<Option<SecretValue>, SecretsError> {
        let n = self.gets.fetch_add(1, Ordering::SeqCst) + 1;
        if self.fail_get.load(Ordering::SeqCst) {
            return Err(self.locked());
        }
        let swap = self.swap.lock().unwrap().clone();
        if let Some((_, to)) = swap.filter(|(at, _)| *at == n) {
            match to {
                Some(to) => self.inner.set(vault, key, &v(&to))?,
                None => {
                    self.inner.delete(vault, key)?;
                }
            }
        }
        self.inner.get(vault, key)
    }
    fn set(
        &self,
        vault: &VaultName,
        key: &SecretKey,
        value: &SecretValue,
    ) -> Result<(), SecretsError> {
        self.sets.fetch_add(1, Ordering::SeqCst);
        if self.fail_set.load(Ordering::SeqCst) {
            return Err(self.locked());
        }
        if self.time_out_set.load(Ordering::SeqCst) {
            return Err(SecretsError::Timeout {
                backend: self.id.to_string(),
                operation: "set",
                vault: vault.to_string(),
                key: key.to_string(),
                waited: Duration::from_secs(1),
            });
        }
        self.inner.set(vault, key, value)?;
        #[cfg(unix)]
        if let Some(root) = self.break_index.lock().unwrap().as_deref() {
            set_mode(root, 0o500);
        }
        Ok(())
    }
    fn delete(&self, vault: &VaultName, key: &SecretKey) -> Result<bool, SecretsError> {
        if self.fail_delete.load(Ordering::SeqCst) {
            return Err(self.locked());
        }
        self.inner.delete(vault, key)
    }
    fn holds_agent_controls(&self) -> bool {
        true
    }
    fn control_item(
        &self,
        item: ControlItem,
        vault: &VaultName,
        key: Option<&SecretKey>,
    ) -> Result<bool, SecretsError> {
        self.inner.control_item(item, vault, key)
    }
    fn set_control_item(
        &self,
        item: ControlItem,
        vault: &VaultName,
        key: Option<&SecretKey>,
        present: bool,
    ) -> Result<(), SecretsError> {
        self.inner.set_control_item(item, vault, key, present)
    }
}

/// `inner` as one caller sees it: that caller's second read (its re-check)
/// takes the value, says so, then waits until the test drops the sender.
///
/// Why: the wait holds one `set` between its re-check and its first write
/// with no sleep. A panicking test drops the sender, so nothing hangs.
#[derive(Debug)]
struct Parked {
    inner: Arc<Fake>,
    reads: AtomicUsize,
    reached: Sender<()>,
    release: Mutex<Receiver<()>>,
}

impl Parked {
    /// `(the mirror, "it is parked", "let it go on")`.
    fn over(inner: &Arc<Fake>) -> (Self, Receiver<()>, Sender<()>) {
        let (reached, parked) = channel();
        let (go, release) = channel();
        let mirror = Self {
            inner: Arc::clone(inner),
            reads: AtomicUsize::new(0),
            reached,
            release: Mutex::new(release),
        };
        (mirror, parked, go)
    }
}

impl SecretBackend for Parked {
    fn id(&self) -> BackendId {
        self.inner.id()
    }
    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }
    fn get(&self, vault: &VaultName, key: &SecretKey) -> Result<Option<SecretValue>, SecretsError> {
        let read = self.inner.get(vault, key);
        if self.reads.fetch_add(1, Ordering::SeqCst) == 1 {
            let _ = self.reached.send(());
            // Ends when the test drops its sender; nothing is ever sent.
            let _ = self.release.lock().unwrap().recv();
        }
        read
    }
    fn set(
        &self,
        vault: &VaultName,
        key: &SecretKey,
        value: &SecretValue,
    ) -> Result<(), SecretsError> {
        self.inner.set(vault, key, value)
    }
    fn delete(&self, vault: &VaultName, key: &SecretKey) -> Result<bool, SecretsError> {
        self.inner.delete(vault, key)
    }
}

#[cfg(unix)]
fn set_mode(dir: &std::path::Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
}

struct Fx {
    _tmp: TempDir,
    keychain: Arc<Fake>,
    onepassword: Arc<Fake>,
    store: SecretStore,
}

fn fx(k: Option<&str>, o: Option<&str>) -> Fx {
    let tmp = TempDir::new().unwrap();
    let keychain = Fake::holding("keychain", k);
    let onepassword = Fake::holding("onepassword", o);
    let store = SecretStore::new(
        Arc::clone(&keychain) as Arc<dyn SecretBackend>,
        NamesIndex::at(tmp.path().join("index")),
    );
    Fx {
        _tmp: tmp,
        keychain,
        onepassword,
        store,
    }
}

impl Fx {
    /// A new store over the same Keychain and a clone of the same index, as
    /// the server builds one per request.
    fn request_store(&self) -> SecretStore {
        SecretStore::new(
            Arc::clone(&self.keychain) as Arc<dyn SecretBackend>,
            self.store.index().clone(),
        )
    }

    fn set_as(&self, value: &str, writer: StoreWriter) -> Result<SetResponse, SecretsError> {
        dual_set(
            &self.store,
            self.onepassword.as_ref(),
            MIRROR_OP_CAP,
            &vault(),
            &key(),
            &v(value),
            writer,
        )
    }

    fn set(&self, value: &str) -> SetResponse {
        self.set_as(value, StoreWriter::Person).unwrap()
    }

    /// [`Self::set_as`] by a person whose index publish fails after the
    /// Keychain write; the index root is writable again afterwards.
    #[cfg(unix)]
    fn set_with_a_failing_index(&self, value: &str) -> Result<SetResponse, SecretsError> {
        let root = self.store.index().root().to_path_buf();
        *self.keychain.break_index.lock().unwrap() = Some(root.clone());
        let result = self.set_as(value, StoreWriter::Person);
        *self.keychain.break_index.lock().unwrap() = None;
        set_mode(&root, 0o700);
        result
    }

    fn values(&self) -> (Option<String>, Option<String>) {
        (self.keychain.value(), self.onepassword.value())
    }
}

/// `(keychain outcome, keychain reason, 1Password outcome, 1Password reason)`.
fn outcomes(response: &SetResponse) -> (StoreOutcome, Option<&str>, StoreOutcome, Option<&str>) {
    outcomes_from("keychain", response)
}

/// [`outcomes`] of a response whose first store must have the id `primary`.
fn outcomes_from<'a>(
    primary: &str,
    response: &'a SetResponse,
) -> (StoreOutcome, Option<&'a str>, StoreOutcome, Option<&'a str>) {
    assert_eq!(response.backends.len(), 2, "{response:?}");
    let (k, o) = (&response.backends[0], &response.backends[1]);
    assert_eq!(
        (k.backend.as_str(), o.backend.as_str()),
        (primary, "onepassword")
    );
    (
        k.outcome,
        k.reason.as_deref(),
        o.outcome,
        o.reason.as_deref(),
    )
}

/// Why: design §2.3 — the table is the contract; a row that slips writes
/// over a copy the owner changed.
/// Test: itself.
#[test]
fn dual_set_decide_covers_every_table_row() {
    let (n, old, other) = (v(NEW), v(OLD), v(OTHER));
    let table: [(Option<&SecretValue>, Option<&SecretValue>, Row); 9] = [
        (None, None, Row::CreateBoth),
        (Some(&old), Some(&old), Row::UpdateBoth),
        (Some(&n), Some(&n), Row::Same),
        (Some(&n), None, Row::MirrorOnly),
        (None, Some(&n), Row::PrimaryOnly),
        // Row 6: K present, O absent, K != N; and its mirror image.
        (Some(&old), None, Row::Stop),
        (None, Some(&old), Row::Stop),
        // Row 6: the copies differ from each other.
        (Some(&n), Some(&old), Row::Stop),
        (Some(&old), Some(&other), Row::Stop),
    ];
    for (k, o, row) in table {
        assert_eq!(decide(k, o, &n), row, "K={k:?} O={o:?}");
    }
}

/// Why: AC1 — rows 1-6 write exactly what design §2.3 says, and the
/// response carries one outcome per store.
/// Test: itself.
#[test]
fn dual_set_row_table_writes_exactly_what_the_design_says() {
    use StoreOutcome::*;
    type Case = (
        Option<&'static str>,
        Option<&'static str>,
        (StoreOutcome, StoreOutcome),
    );
    let cases: [Case; 5] = [
        (None, None, (Saved, Saved)),
        (Some(OLD), Some(OLD), (Updated, Updated)),
        (Some(NEW), Some(NEW), (ExistsSame, ExistsSame)),
        (Some(NEW), None, (ExistsSame, Saved)),
        (None, Some(NEW), (Saved, ExistsSame)),
    ];
    for (k, o, (want_k, want_o)) in cases {
        let fx = fx(k, o);
        let response = fx.set(NEW);
        let (got_k, _, got_o, _) = outcomes(&response);
        assert_eq!((got_k, got_o), (want_k, want_o), "K={k:?} O={o:?}");
        assert!(!response.reconciliation_needed);
        assert_eq!(fx.values(), (Some(NEW.into()), Some(NEW.into())));
        // #14103: rows 3 and 4 skip the Keychain write.
        let keychain_writes = fx.keychain.sets.load(Ordering::SeqCst);
        assert_eq!(
            keychain_writes,
            usize::from(want_k != ExistsSame),
            "K={k:?} O={o:?}"
        );
        assert_eq!(
            fx.onepassword.sets.load(Ordering::SeqCst),
            usize::from(want_o != ExistsSame),
            "K={k:?} O={o:?}"
        );
        assert_ne!(response.outcome, SetOutcome::Stopped);
        assert_eq!(fx.store.index().list(&vault()).unwrap().len(), 1);
    }

    // Row 6: each store holding a copy other than N is the one at fault.
    type Stop = (
        Option<&'static str>,
        Option<&'static str>,
        (StoreOutcome, StoreOutcome),
    );
    let stops: [Stop; 4] = [
        (Some(OLD), None, (Conflict, Skipped)),
        (None, Some(OLD), (Skipped, Conflict)),
        (Some(NEW), Some(OLD), (Skipped, Conflict)),
        (Some(OLD), Some(OTHER), (Conflict, Conflict)),
    ];
    for (k, o, (want_k, want_o)) in stops {
        let fx = fx(k, o);
        let response = fx.set(NEW);
        let (got_k, k_reason, got_o, o_reason) = outcomes(&response);
        assert_eq!((got_k, got_o), (want_k, want_o), "K={k:?} O={o:?}");
        for (got, why) in [(got_k, k_reason), (got_o, o_reason)] {
            let want = (got == Conflict).then_some(reason::RECONCILIATION_NEEDED);
            assert_eq!(why, want);
        }
        assert_eq!(response.outcome, SetOutcome::Stopped);
        assert!(response.reconciliation_needed);
        assert_eq!(
            fx.values(),
            (k.map(Into::into), o.map(Into::into)),
            "nothing written"
        );
        assert_eq!(fx.keychain.sets.load(Ordering::SeqCst), 0);
        assert_eq!(fx.onepassword.sets.load(Ordering::SeqCst), 0);
        assert!(fx.store.index().list(&vault()).unwrap().is_empty());
    }
}

/// Why: design §2.3 — any `?` writes nothing to either store; a locked
/// store is `failed(locked)`, never `conflict`.
/// Test: itself.
#[test]
fn dual_set_stops_on_an_unknown_prior_and_writes_nothing() {
    let fx = fx(Some(OLD), Some(OLD));
    fx.onepassword.fail_get.store(true, Ordering::SeqCst);
    let response = fx.set(NEW);
    let got = outcomes(&response);
    assert_eq!(
        got,
        (
            StoreOutcome::Skipped,
            None,
            StoreOutcome::Failed,
            Some(reason::LOCKED)
        )
    );
    assert_eq!(response.outcome, SetOutcome::Stopped);
    assert!(!response.reconciliation_needed, "nothing moved");
    assert_eq!(fx.values(), (Some(OLD.into()), Some(OLD.into())));

    let fx = fx_k_locked();
    let response = fx.set(NEW);
    let got = outcomes(&response);
    assert_eq!(
        got,
        (
            StoreOutcome::Failed,
            Some(reason::LOCKED),
            StoreOutcome::Skipped,
            None
        )
    );
    assert_eq!(
        fx.onepassword.gets.load(Ordering::SeqCst),
        0,
        "1Password was read"
    );
    assert_eq!(fx.onepassword.value(), None);
}

fn fx_k_locked() -> Fx {
    let fx = fx(None, None);
    fx.keychain.fail_get.store(true, Ordering::SeqCst);
    fx
}

/// Why: design §2.3 concurrency check — a copy changed between the first
/// read and the re-check stops before any write, in either store.
/// Test: itself.
#[test]
fn dual_set_recheck_difference_stops_before_any_write() {
    // The Keychain copy changes between read 1 and the re-check (read 2).
    let fx1 = fx(Some(OLD), Some(OLD));
    fx1.keychain.swap_on_read(2, Some(OTHER));
    let response = fx1.set(NEW);
    let got = outcomes(&response);
    assert_eq!(got.0, StoreOutcome::Conflict);
    assert_eq!(got.2, StoreOutcome::Skipped);
    assert_eq!(fx1.values(), (Some(OTHER.into()), Some(OLD.into())));
    assert_eq!(fx1.keychain.sets.load(Ordering::SeqCst), 0);
    assert_eq!(fx1.onepassword.sets.load(Ordering::SeqCst), 0);

    // The 1Password copy appears between read 1 and its first re-check.
    let fx2 = fx(None, None);
    fx2.onepassword.swap_on_read(2, Some(OTHER));
    let response = fx2.set(NEW);
    let got = outcomes(&response);
    assert_eq!(
        (got.0, got.2),
        (StoreOutcome::Skipped, StoreOutcome::Conflict)
    );
    assert_eq!(fx2.values(), (None, Some(OTHER.into())));
    assert_eq!(
        fx2.keychain.sets.load(Ordering::SeqCst),
        0,
        "a write before the re-checks"
    );

    // Changed after the primary write, before the mirror write (read 3).
    let fx3 = fx(Some(OLD), Some(OLD));
    fx3.onepassword.swap_on_read(3, Some(OTHER));
    let response = fx3.set(NEW);
    let got = outcomes(&response);
    assert_eq!(
        (got.0, got.2),
        (StoreOutcome::Updated, StoreOutcome::Conflict)
    );
    assert!(response.reconciliation_needed);
    assert_eq!(fx3.onepassword.sets.load(Ordering::SeqCst), 0);
    assert_eq!(fx3.values(), (Some(NEW.into()), Some(OTHER.into())));
}

/// Why: design §2.5 worked example — a mirror that fails mid-update leaves
/// `updated / failed`, reported as `reconciliation_needed`, with nothing
/// deleted or rolled back; the same save again is row 6 and writes nothing.
/// A new key's partial write retries safely as row 4.
/// Test: itself.
#[test]
fn dual_set_partial_write_reports_reconciliation_and_a_retry_writes_nothing() {
    let fx1 = fx(Some(OLD), Some(OLD));
    fx1.onepassword.fail_set.store(true, Ordering::SeqCst);
    let response = fx1.set(NEW);
    let got = outcomes(&response);
    assert_eq!(
        got,
        (
            StoreOutcome::Updated,
            None,
            StoreOutcome::Failed,
            Some(reason::LOCKED)
        )
    );
    assert!(response.reconciliation_needed);
    assert_eq!(
        fx1.values(),
        (Some(NEW.into()), Some(OLD.into())),
        "no rollback"
    );

    fx1.onepassword.fail_set.store(false, Ordering::SeqCst);
    let retry = fx1.set(NEW);
    let got = outcomes(&retry);
    assert_eq!(
        (got.0, got.2),
        (StoreOutcome::Skipped, StoreOutcome::Conflict)
    );
    assert_eq!(retry.outcome, SetOutcome::Stopped);
    assert!(retry.reconciliation_needed);
    assert_eq!(fx1.values(), (Some(NEW.into()), Some(OLD.into())));
    let other = fx1.set(OTHER);
    assert_eq!(
        other.outcome,
        SetOutcome::Stopped,
        "a different value stops too"
    );
    assert_eq!(fx1.values(), (Some(NEW.into()), Some(OLD.into())));

    // A new key: Keychain saved, 1Password failed; the retry is row 4.
    let fx2 = fx(None, None);
    fx2.onepassword.fail_set.store(true, Ordering::SeqCst);
    assert!(fx2.set(NEW).reconciliation_needed);
    fx2.onepassword.fail_set.store(false, Ordering::SeqCst);
    let retry = fx2.set(NEW);
    let got = outcomes(&retry);
    assert_eq!(
        (got.0, got.2),
        (StoreOutcome::ExistsSame, StoreOutcome::Saved)
    );
    assert!(!retry.reconciliation_needed);
    assert_eq!(fx2.values(), (Some(NEW.into()), Some(NEW.into())));
}

/// Why: design §4 issue 1 AC3 — the primary is written first, and the
/// mirror is never written when the primary fails.
/// Test: itself.
#[test]
fn dual_set_primary_failure_never_writes_the_mirror() {
    for (k, o) in [(None, None), (Some(OLD), Some(OLD))] {
        let fx = fx(k, o);
        fx.keychain.fail_set.store(true, Ordering::SeqCst);
        let err = fx.set_as(NEW, StoreWriter::Person).unwrap_err();
        assert!(matches!(err, SecretsError::BackendLocked { .. }), "{err:?}");
        assert_eq!(fx.onepassword.sets.load(Ordering::SeqCst), 0);
        assert_eq!(fx.onepassword.value(), o.map(Into::into));
    }
}

/// Why: design §2.5 — row 2, the Keychain takes the new value and then the
/// index write fails: the caller got a bare error, and with no index row
/// the user's existing Keychain item was deleted. Both stores must be
/// reported, and an item that was there before stays.
/// Test: itself.
#[cfg(unix)]
#[test]
fn dual_set_index_failure_after_the_keychain_write_reports_both_stores() {
    for indexed in [true, false] {
        let fx = fx(Some(OLD), Some(OLD));
        if indexed {
            let index = fx.store.index();
            index.upsert(&vault(), &key(), OLD.len(), 1).unwrap();
        }
        let result = fx.set_with_a_failing_index(NEW);
        assert_eq!(
            fx.values(),
            (Some(NEW.into()), Some(OLD.into())),
            "indexed={indexed}: the Keychain item was deleted, or 1Password written"
        );
        let response = result.expect("one outcome per store, not a bare error");
        assert_eq!(
            outcomes(&response),
            (
                StoreOutcome::Updated,
                Some("index_failed"),
                StoreOutcome::Skipped,
                None
            ),
            "indexed={indexed}"
        );
        assert!(response.reconciliation_needed, "indexed={indexed}");
        assert_eq!(response.outcome, SetOutcome::Updated, "not `stopped`");
        assert_eq!(fx.onepassword.sets.load(Ordering::SeqCst), 0);
        let shown = format!("{response:?}");
        assert!(!shown.contains(NEW) && !shown.contains(OLD), "{shown}");
    }
}

/// Why: rows 1 and 5 — an item this call made is removed again when the
/// index write fails, so nothing changed and the plain error is right; when
/// that removal fails too, the new item stays and both stores are reported.
/// Test: itself.
#[cfg(unix)]
#[test]
fn dual_set_index_failure_on_a_new_item_is_undone_or_reported() {
    for o in [None, Some(NEW)] {
        let fx1 = fx(None, o);
        let err = fx1.set_with_a_failing_index(NEW).unwrap_err();
        assert!(matches!(err, SecretsError::Io { .. }), "{err:?}");
        assert_eq!(fx1.values(), (None, o.map(Into::into)), "O={o:?}");

        let fx2 = fx(None, o);
        fx2.keychain.fail_delete.store(true, Ordering::SeqCst);
        let response = fx2
            .set_with_a_failing_index(NEW)
            .expect("one outcome per store, not a bare error");
        assert_eq!(
            outcomes(&response),
            (
                StoreOutcome::Saved,
                Some("index_failed"),
                StoreOutcome::Skipped,
                None
            ),
            "O={o:?}"
        );
        assert!(response.reconciliation_needed);
        assert_eq!(fx2.values(), (Some(NEW.into()), o.map(Into::into)));
    }
}

/// Why: a Keychain write cut at its time limit may still land once its
/// prompt is approved, so its state is unknown: both stores are reported,
/// never a bare error, and 1Password is not written.
/// Test: itself.
#[test]
fn dual_set_keychain_write_timeout_reports_both_stores() {
    let fx = fx(Some(OLD), Some(OLD));
    fx.keychain.time_out_set.store(true, Ordering::SeqCst);
    let response = fx
        .set_as(NEW, StoreWriter::Person)
        .expect("one outcome per store, not a bare error");
    assert_eq!(
        outcomes(&response),
        (
            StoreOutcome::Failed,
            Some(reason::TIMEOUT),
            StoreOutcome::Skipped,
            None
        )
    );
    assert!(response.reconciliation_needed);
    assert_ne!(response.outcome, SetOutcome::Stopped, "it may have landed");
    assert_eq!(fx.onepassword.sets.load(Ordering::SeqCst), 0);
}

/// Why: design §2.3 — two sets of one key could both pass their re-checks;
/// the later one then wrote the Keychain over the first, whose caller had
/// been told `updated`/`updated`, and the stores differed.
/// What: set B is held between its re-check and its first write while set A
/// runs. A must not finish: it gives up waiting with nothing written. B then
/// writes both stores, and A's retry does too.
/// Test: itself.
#[test]
fn dual_set_two_sets_of_one_key_never_leave_the_stores_apart() {
    let fx = fx(Some(OLD), Some(OLD));
    let (mirror, parked, go) = Parked::over(&fx.onepassword);
    let store_b = fx.request_store();
    let (a, b) = std::thread::scope(|scope| {
        let mirror = &mirror;
        let b = scope.spawn(move || {
            let (new, person) = (v(OTHER), StoreWriter::Person);
            dual_set(
                &store_b,
                mirror,
                MIRROR_OP_CAP,
                &vault(),
                &key(),
                &new,
                person,
            )
        });
        parked
            .recv_timeout(Duration::from_secs(30))
            .expect("set B reaches its re-check");
        // The short cap bounds A's wait; B stays parked however long it is.
        let a = dual_set(
            &fx.request_store(),
            fx.onepassword.as_ref(),
            Duration::from_millis(50),
            &vault(),
            &key(),
            &v(NEW),
            StoreWriter::Person,
        );
        drop(go);
        (a, b.join().unwrap().unwrap())
    });
    let (k, o) = fx.values();
    assert!(
        k == o,
        "the stores differ, and set A was told {:?}",
        a.map(|response| response.backends)
    );
    assert!(matches!(a, Err(SecretsError::LockTimeout { .. })), "{a:?}");
    assert_eq!(k.as_deref(), Some(OTHER), "set B wrote both stores");
    let both = (StoreOutcome::Updated, None, StoreOutcome::Updated, None);
    assert_eq!(outcomes(&b), both);

    assert_eq!(outcomes(&fx.set(NEW)), both, "A's retry");
    assert_eq!(fx.values(), (Some(NEW.into()), Some(NEW.into())));
}

/// Why: one slow `op` may hold up its own key, never another key of the
/// same vault.
/// Test: itself.
#[test]
fn dual_set_of_another_key_does_not_wait_for_a_parked_one() {
    let fx = fx(Some(OLD), Some(OLD));
    let (mirror, parked, go) = Parked::over(&fx.onepassword);
    let store_b = fx.request_store();
    let (other_key, b) = std::thread::scope(|scope| {
        let mirror = &mirror;
        let b = scope.spawn(move || {
            let (new, person) = (v(NEW), StoreWriter::Person);
            dual_set(
                &store_b,
                mirror,
                MIRROR_OP_CAP,
                &vault(),
                &key(),
                &new,
                person,
            )
        });
        parked
            .recv_timeout(Duration::from_secs(30))
            .expect("set B reaches its re-check");
        let other_key = dual_set(
            &fx.request_store(),
            fx.onepassword.as_ref(),
            MIRROR_OP_CAP,
            &vault(),
            &SecretKey::new("OTHER_TOKEN").unwrap(),
            &v(NEW),
            StoreWriter::Person,
        );
        drop(go);
        (other_key, b.join().unwrap().unwrap())
    });
    let saved = (StoreOutcome::Saved, None, StoreOutcome::Saved, None);
    assert_eq!(outcomes(&other_key.unwrap()), saved);
    let updated = (StoreOutcome::Updated, None, StoreOutcome::Updated, None);
    assert_eq!(outcomes(&b), updated);
}

/// Why: AC1 — on rows 3 and 4 the Keychain write is skipped, but the agent
/// deny and the index check still refuse the call before 1Password is
/// written.
/// Test: itself.
#[test]
fn dual_set_denied_or_index_failing_key_writes_nothing_on_rows_3_and_4() {
    for o in [Some(NEW), None] {
        // A denied key, written by an agent.
        let fx1 = fx(None, o);
        fx1.store.set(&vault(), &key(), &v(NEW)).unwrap();
        fx1.store
            .set_agents_may_use(&vault(), &key(), false)
            .unwrap();
        let err = fx1.set_as(NEW, StoreWriter::Agent).unwrap_err();
        assert!(
            matches!(err, SecretsError::AgentUseRefused { .. }),
            "{err:?}"
        );
        assert_eq!(fx1.onepassword.sets.load(Ordering::SeqCst), 0);
        assert_eq!(fx1.onepassword.value(), o.map(Into::into));

        // A corrupt index, written by the operator.
        let fx2 = fx(None, o);
        fx2.store.set(&vault(), &key(), &v(NEW)).unwrap();
        let index_file = fx2.store.index().path_for(&vault());
        std::fs::write(&index_file, "{ not json").unwrap();
        let err = fx2.set_as(NEW, StoreWriter::Person).unwrap_err();
        assert!(matches!(err, SecretsError::IndexCorrupt { .. }), "{err:?}");
        assert_eq!(fx2.onepassword.sets.load(Ordering::SeqCst), 0);
        assert_eq!(fx2.onepassword.value(), o.map(Into::into));
        assert_eq!(fx2.keychain.value(), Some(NEW.into()), "nothing deleted");
    }
}

/// Why: AC4 — a reason is a fixed code: no value, and no backend text.
/// Test: itself.
#[test]
fn dual_set_failures_report_a_code_never_a_value() {
    let cases = [
        (
            SecretsError::DeadlineExceeded {
                backend: "onepassword".into(),
                vault: "trusty/acme/web".into(),
                key: "API_TOKEN".into(),
            },
            reason::TIMEOUT,
        ),
        (
            SecretsError::BackendNotEnabled {
                backend: "onepassword".into(),
            },
            reason::UNAVAILABLE,
        ),
        (
            SecretsError::Backend {
                backend: "onepassword".into(),
                vault: "trusty/acme/web".into(),
                key: "API_TOKEN".into(),
                reason: "anything else".into(),
            },
            reason::BACKEND_FAILED,
        ),
    ];
    for (error, code) in cases {
        assert_eq!(reason_code(&error), code, "{error:?}");
    }
    let fx = fx(Some(OLD), Some(OLD));
    fx.onepassword.fail_set.store(true, Ordering::SeqCst);
    let response = fx.set(NEW);
    let shown = format!("{response:?} {}", serde_json::to_string(&response).unwrap());
    for value in [NEW, OLD] {
        assert!(!shown.contains(value), "{shown}");
    }
}

/// The 1Password shim as the mirror, for the time cap and argv checks.
#[cfg(all(unix, feature = "cli-backends"))]
mod over_the_shim {
    use std::time::{Duration, Instant};

    use super::*;
    use crate::store::onepassword::shim::OpShim;

    fn store(tmp: &TempDir) -> (Arc<MemoryBackend>, SecretStore) {
        let keychain = Arc::new(MemoryBackend::new());
        let store = SecretStore::new(
            Arc::clone(&keychain) as Arc<dyn SecretBackend>,
            NamesIndex::at(tmp.path().join("index")),
        );
        (keychain, store)
    }

    /// `super::outcomes` for [`store`]'s primary, whose id is `memory`.
    fn outcomes(
        response: &SetResponse,
    ) -> (StoreOutcome, Option<&str>, StoreOutcome, Option<&str>) {
        outcomes_from("memory", response)
    }

    /// Why: AC4 — one total cap covers every `op` call of a request: a hung
    /// `op` read cannot hold the reply, and the Keychain outcome is still
    /// returned (`skipped`, since nothing may be written on a `?`).
    /// Test: itself.
    #[test]
    fn dual_set_time_cap_fires_on_a_hung_read_and_still_reports_the_keychain() {
        let tmp = TempDir::new().unwrap();
        let shim = OpShim::new();
        shim.delay("list", 30);
        let mirror = shim.backend(&tmp.path().join("tmp"));
        let (keychain, store) = store(&tmp);
        let started = Instant::now();
        let cap = Duration::from_secs(1);
        let response = dual_set(
            &store,
            &mirror,
            cap,
            &vault(),
            &key(),
            &v(NEW),
            StoreWriter::Person,
        )
        .unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the cap did not fire"
        );
        assert_eq!(response.backends[0].outcome, StoreOutcome::Skipped);
        assert_eq!(
            (
                response.backends[1].outcome,
                response.backends[1].reason.as_deref()
            ),
            (StoreOutcome::Failed, Some(reason::TIMEOUT))
        );
        assert!(keychain.is_empty());
    }

    /// Why: AC4 — the cap is one total over every `op` call. Each listing
    /// here ends within it; the second one crosses it. A cap per call would
    /// let every call finish and both stores be written.
    /// Test: itself.
    #[test]
    fn dual_set_time_cap_is_a_total_over_all_op_calls() {
        let tmp = TempDir::new().unwrap();
        let shim = OpShim::new();
        shim.delay("list", 3);
        let mirror = shim.backend(&tmp.path().join("tmp"));
        let (keychain, store) = store(&tmp);
        let response = dual_set(
            &store,
            &mirror,
            Duration::from_secs(5),
            &vault(),
            &key(),
            &v(NEW),
            StoreWriter::Person,
        )
        .unwrap();
        assert_eq!(
            outcomes(&response),
            (
                StoreOutcome::Skipped,
                None,
                StoreOutcome::Failed,
                Some(reason::TIMEOUT)
            )
        );
        let calls = shim.calls();
        assert_eq!(calls.lines().count(), 2, "one call used the cap: {calls}");
        assert!(keychain.is_empty());
        assert!(shim.items().is_empty());
    }

    /// A mirrored `set` of [`NEW`] over `shim`; the response and whether
    /// the Keychain is still empty.
    fn set_over(shim: &OpShim) -> (SetResponse, bool) {
        let tmp = TempDir::new().unwrap();
        let mirror = shim.backend(&tmp.path().join("tmp"));
        let (keychain, store) = store(&tmp);
        let response = dual_set(
            &store,
            &mirror,
            MIRROR_OP_CAP,
            &vault(),
            &key(),
            &v(NEW),
            StoreWriter::Person,
        )
        .unwrap();
        (response, keychain.is_empty())
    }

    /// Why: design §2.3 row 6 — "isn't a vault" is also what `op` says for a
    /// vault this identity cannot see, so the 1Password prior is unknown and
    /// neither store is written.
    /// Test: itself.
    #[test]
    fn dual_set_into_a_missing_or_hidden_vault_writes_nothing() {
        let shim = OpShim::new();
        shim.fail(
            "list",
            "[ERROR] \"trusty/acme/web\" isn't a vault in this account.",
        );
        let (response, keychain_empty) = set_over(&shim);
        assert_eq!(
            outcomes(&response),
            (
                StoreOutcome::Skipped,
                None,
                StoreOutcome::Failed,
                Some(reason::NO_VAULT)
            )
        );
        assert_eq!(response.outcome, SetOutcome::Stopped);
        assert!(!response.reconciliation_needed);
        assert!(keychain_empty, "written against an unknown prior");
        assert!(!shim.calls().contains("item create"), "{}", shim.calls());
    }

    /// Why: only a JSON array is an item listing. Blank or malformed output
    /// with exit 0 read as an empty vault, so the Keychain was written and a
    /// second item with the same title could be created.
    /// Test: itself.
    #[test]
    fn dual_set_on_a_blank_or_malformed_item_list_writes_nothing() {
        for output in ["", "  \n", "not json", "{}", "null"] {
            let shim = OpShim::new();
            shim.answer("list", output);
            let (response, keychain_empty) = set_over(&shim);
            assert_eq!(
                outcomes(&response),
                (
                    StoreOutcome::Skipped,
                    None,
                    StoreOutcome::Failed,
                    Some(reason::BACKEND_FAILED)
                ),
                "{output:?}"
            );
            assert!(keychain_empty, "{output:?}");
            assert!(!shim.calls().contains("item create"), "{output:?}");
        }
        // An actual empty array is an empty vault: row 1 creates both.
        let shim = OpShim::new();
        shim.answer("list", "[]\n");
        let (response, keychain_empty) = set_over(&shim);
        let saved = (StoreOutcome::Saved, None, StoreOutcome::Saved, None);
        assert_eq!(outcomes(&response), saved);
        assert!(!keychain_empty);
    }

    /// Why: AC4 — a hung `op` write after the Keychain write is cut at the
    /// cap; the Keychain outcome `saved` comes back with the mirror's
    /// `failed(timeout)` and `reconciliation_needed`. The value never
    /// reaches argv or the environment.
    /// Test: itself.
    #[test]
    fn dual_set_time_cap_fires_on_a_hung_write_after_the_keychain_saved() {
        let tmp = TempDir::new().unwrap();
        let shim = OpShim::new();
        shim.delay("create", 30);
        let mirror = shim.backend(&tmp.path().join("tmp"));
        let (keychain, store) = store(&tmp);
        let started = Instant::now();
        let cap = Duration::from_secs(4);
        let response = dual_set(
            &store,
            &mirror,
            cap,
            &vault(),
            &key(),
            &v(NEW),
            StoreWriter::Person,
        )
        .unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(15),
            "the cap did not fire"
        );
        assert_eq!(response.backends[0].outcome, StoreOutcome::Saved);
        assert_eq!(response.backends[1].outcome, StoreOutcome::Failed);
        assert_eq!(
            response.backends[1].reason.as_deref(),
            Some(reason::TIMEOUT)
        );
        assert!(response.reconciliation_needed);
        assert_eq!(keychain.len(), 1);
        let shown = format!(
            "{}{}{response:?}{}",
            shim.calls(),
            shim.env_log(),
            serde_json::to_string(&response).unwrap()
        );
        assert!(!shown.contains(NEW), "{shown}");
    }
}
