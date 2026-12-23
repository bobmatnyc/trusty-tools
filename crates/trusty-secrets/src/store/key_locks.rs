//! One turn at a time per (vault, key) for mirrored sets (#14103).
//!
//! Why: design §2.3 — two mirrored sets of one key could both pass their
//! re-checks and leave the two stores different while one caller was told
//! both were updated. The index lock cannot serve here: it is per vault, so
//! one slow `op` would hold every key of the vault.
//! What: [`KeyLocks`] is a set of the pairs whose turn is taken, in this
//! process only. The index and its clones share one, so every request of a
//! server does. Lock order: a turn is taken before the index lock and never
//! while holding it, so the two cannot deadlock.
//! Test: beside this file, and
//! `dual_set_two_sets_of_one_key_never_leave_the_stores_apart`.

use std::collections::BTreeSet;
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::Duration;

use crate::api::{SecretKey, VaultName};

/// The (vault, key) pairs whose turn is taken.
#[derive(Debug, Default)]
pub(crate) struct KeyLocks {
    taken: Mutex<BTreeSet<(VaultName, SecretKey)>>,
    freed: Condvar,
}

/// One caller's turn; dropping it, by a panic too, lets the next one in.
#[derive(Debug)]
pub(crate) struct KeyTurn<'a> {
    locks: &'a KeyLocks,
    pair: (VaultName, SecretKey),
}

impl KeyLocks {
    /// The turn for `key` in `vault`, or `None` when it is still taken after
    /// `wait`.
    ///
    /// What: a poisoned mutex is used as it is; the set is never left half
    /// changed.
    /// Test: `key_locks_hold_one_pair_only_and_bound_the_wait`,
    /// `key_locks_wake_a_waiter_when_the_turn_ends`.
    pub(crate) fn acquire(
        &self,
        vault: &VaultName,
        key: &SecretKey,
        wait: Duration,
    ) -> Option<KeyTurn<'_>> {
        let pair = (vault.clone(), key.clone());
        let taken = self.taken.lock().unwrap_or_else(PoisonError::into_inner);
        let (mut taken, _) = self
            .freed
            .wait_timeout_while(taken, wait, |taken| taken.contains(&pair))
            .unwrap_or_else(PoisonError::into_inner);
        taken
            .insert(pair.clone())
            // Lazy: a `KeyTurn` built for a refusal would free the holder's.
            .then(|| KeyTurn { locks: self, pair })
    }
}

impl Drop for KeyTurn<'_> {
    fn drop(&mut self) {
        self.locks
            .taken
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.pair);
        // All: waiters for other pairs share the condition variable.
        self.locks.freed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair(key: &str) -> (VaultName, SecretKey) {
        (
            VaultName::new("trusty/acme/web").unwrap(),
            SecretKey::new(key).unwrap(),
        )
    }

    /// Why: a taken turn must stop its own pair after a bounded wait, leave
    /// every other pair free, and end with its holder, a panic included.
    /// Test: itself.
    #[test]
    fn key_locks_hold_one_pair_only_and_bound_the_wait() {
        let locks = KeyLocks::default();
        let ((vault, a), (_, b)) = (pair("A_KEY"), pair("B_KEY"));
        let turn = locks.acquire(&vault, &a, Duration::ZERO).unwrap();
        assert!(
            locks
                .acquire(&vault, &a, Duration::from_millis(20))
                .is_none()
        );
        // The refused call took nothing: the pair is still the holder's.
        assert!(locks.acquire(&vault, &a, Duration::ZERO).is_none());
        assert!(locks.acquire(&vault, &b, Duration::ZERO).is_some());
        drop(turn);
        assert!(locks.acquire(&vault, &a, Duration::ZERO).is_some());

        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _turn = locks.acquire(&vault, &a, Duration::ZERO);
            panic!("unwind");
        }));
        assert!(unwound.is_err());
        assert!(locks.acquire(&vault, &a, Duration::ZERO).is_some());
    }

    /// Why: a waiter must get the turn when it ends, not at its bound.
    /// Test: itself.
    #[test]
    fn key_locks_wake_a_waiter_when_the_turn_ends() {
        let locks = KeyLocks::default();
        let (vault, a) = pair("A_KEY");
        let turn = locks.acquire(&vault, &a, Duration::ZERO).unwrap();
        let got = std::thread::scope(|scope| {
            let waiter =
                scope.spawn(|| locks.acquire(&vault, &a, Duration::from_secs(60)).is_some());
            drop(turn);
            waiter.join().unwrap()
        });
        assert!(got);
    }
}
