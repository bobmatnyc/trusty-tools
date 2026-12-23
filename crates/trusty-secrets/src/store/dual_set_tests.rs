//! Tests for [`super::dual_set`] (#14103, design §2.3–§2.7): every table
//! row, each stop, the re-checks, a partial write and its retry, the agent
//! deny and index checks on rows 3 and 4, the time cap and leak checks.
//!
//! Every store is a fake: [`Fake`] over [`MemoryBackend`], or the fake `op`
//! shim for the time cap. No test reaches a live Keychain, a live `op` or a
//! real secret; every value is a synthetic constant.
//!
//! Test: itself.

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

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
        self.inner.set(vault, key, value)
    }
    fn delete(&self, vault: &VaultName, key: &SecretKey) -> Result<bool, SecretsError> {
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

    fn values(&self) -> (Option<String>, Option<String>) {
        (self.keychain.value(), self.onepassword.value())
    }
}

/// `(keychain outcome, keychain reason, 1Password outcome, 1Password reason)`.
fn outcomes(response: &SetResponse) -> (StoreOutcome, Option<&str>, StoreOutcome, Option<&str>) {
    assert_eq!(response.backends.len(), 2, "{response:?}");
    let (k, o) = (&response.backends[0], &response.backends[1]);
    assert_eq!(
        (k.backend.as_str(), o.backend.as_str()),
        ("keychain", "onepassword")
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
