//! `dashboard_media.SwrCache`: the `/media` and `/briefs` payload cache.
//!
//! Why: building either payload walks every doc root; the owner asked for
//! cached, asynchronous answers.
//! What: [`SwrCache`] keeps one built value per key for a TTL. A fresh
//! entry is returned; a stale one is returned while one background thread
//! rebuilds it; a missing one is built by the caller, concurrent first
//! callers sharing one build. [`SwrCache::invalidate`] drops everything and
//! discards rebuilds that started before it. A failed background rebuild
//! keeps the last good value and is written to stderr. The clock is a
//! parameter.
//! Test: the unit tests below.
// #12299: W4b slice 4.

use std::collections::{HashMap, HashSet};
use std::fmt::Debug;
use std::hash::Hash;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// A payload builder.
pub type Build<V> = Arc<dyn Fn() -> Result<V, String> + Send + Sync>;
/// A monotonic clock in seconds.
pub type MonoClock = Arc<dyn Fn() -> f64 + Send + Sync>;

struct State<K, V> {
    data: HashMap<K, (V, f64)>,
    building: HashSet<K>,
    key_locks: HashMap<K, Arc<Mutex<()>>>,
    epoch: u64,
}

/// Stale-while-revalidate cache of built values, keyed by request shape.
pub struct SwrCache<K, V> {
    ttl: f64,
    clock: MonoClock,
    state: Arc<Mutex<State<K, V>>>,
}

fn guard<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl<K, V> SwrCache<K, V>
where
    K: Eq + Hash + Clone + Debug + Send + 'static,
    V: Clone + Send + 'static,
{
    /// `SwrCache(ttl, clock)`.
    pub fn new(ttl: f64, clock: MonoClock) -> Self {
        Self {
            ttl,
            clock,
            state: Arc::new(Mutex::new(State {
                data: HashMap::new(),
                building: HashSet::new(),
                key_locks: HashMap::new(),
                epoch: 0,
            })),
        }
    }

    /// Drops every entry; a rebuild already running is discarded.
    pub fn invalidate(&self) {
        let mut s = guard(&self.state);
        s.data.clear();
        s.epoch += 1;
    }

    fn store(state: &Mutex<State<K, V>>, clock: &MonoClock, key: K, value: V, epoch: u64) {
        let mut s = guard(state);
        if epoch == s.epoch {
            let at = clock();
            s.data.insert(key, (value, at));
        }
    }

    /// Why: the server answers from the cache and never waits on a rebuild
    /// of a value it already has (`get(key, build)`).
    /// What: the cached value (starting one background rebuild when it is
    /// at least `ttl` old), else the value `build` returns, stored unless
    /// [`Self::invalidate`] ran meanwhile.
    /// Test: `a_stale_entry_is_served_while_one_rebuild_runs`,
    /// `invalidate_discards_a_rebuild_that_started_before_it`,
    /// `first_callers_share_one_build`.
    ///
    /// # Errors
    /// The error of a build the caller itself ran.
    pub fn get(&self, key: K, build: Build<V>) -> Result<V, String> {
        let klock = {
            let mut s = guard(&self.state);
            let epoch = s.epoch;
            if let Some((v, at)) = s.data.get(&key).cloned() {
                if (self.clock)() - at >= self.ttl && !s.building.contains(&key) {
                    s.building.insert(key.clone());
                    let (state, clock) = (Arc::clone(&self.state), Arc::clone(&self.clock));
                    std::thread::spawn(move || {
                        match build() {
                            Ok(v) => Self::store(&state, &clock, key.clone(), v, epoch),
                            Err(e) => eprintln!("media cache: rebuild of {key:?} failed: {e}"),
                        }
                        guard(&state).building.remove(&key);
                    });
                }
                return Ok(v);
            }
            Arc::clone(s.key_locks.entry(key.clone()).or_default())
        };
        let _one = guard(&klock);
        let epoch = {
            let s = guard(&self.state);
            if let Some((v, _)) = s.data.get(&key) {
                return Ok(v.clone());
            }
            s.epoch
        };
        let value = build()?;
        Self::store(&self.state, &self.clock, key, value.clone(), epoch);
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    fn clock_at(t: Arc<Mutex<f64>>) -> MonoClock {
        Arc::new(move || *guard(&t))
    }

    #[test]
    fn a_stale_entry_is_served_while_one_rebuild_runs() {
        let t = Arc::new(Mutex::new(0.0));
        let cache: SwrCache<&str, u32> = SwrCache::new(30.0, clock_at(Arc::clone(&t)));
        let n = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let n2 = Arc::clone(&n);
        let build: Build<u32> = Arc::new(move || {
            let k = n2.fetch_add(1, Ordering::SeqCst);
            let _ = guard(&tx).send(());
            Ok(u32::try_from(k).unwrap_or(0))
        });
        assert_eq!(cache.get("m", Arc::clone(&build)), Ok(0));
        rx.recv().expect("first build");
        assert_eq!(cache.get("m", Arc::clone(&build)), Ok(0), "fresh hit");
        *guard(&t) = 30.0;
        assert_eq!(
            cache.get("m", Arc::clone(&build)),
            Ok(0),
            "stale value served"
        );
        rx.recv().expect("background rebuild ran");
        let mut got = 0;
        for _ in 0..200 {
            got = cache.get("m", Arc::clone(&build)).expect("get");
            if got == 1 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(got, 1, "rebuilt value replaces the stale one");
        assert_eq!(n.load(Ordering::SeqCst), 2, "one rebuild, not one per get");
    }

    #[test]
    fn invalidate_discards_a_rebuild_that_started_before_it() {
        let t = Arc::new(Mutex::new(0.0));
        let cache: SwrCache<&str, u32> = SwrCache::new(1.0, clock_at(Arc::clone(&t)));
        assert_eq!(cache.get("m", Arc::new(|| Ok(1))), Ok(1));
        *guard(&t) = 5.0;
        let (go_tx, go_rx) = mpsc::channel::<()>();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let go_rx = Mutex::new(go_rx);
        let done_tx = Mutex::new(done_tx);
        let slow: Build<u32> = Arc::new(move || {
            let _ = guard(&go_rx).recv();
            let _ = guard(&done_tx).send(());
            Ok(2)
        });
        assert_eq!(cache.get("m", slow), Ok(1));
        cache.invalidate();
        go_tx.send(()).expect("release rebuild");
        done_rx.recv().expect("rebuild finished");
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert_eq!(
            cache.get("m", Arc::new(|| Ok(3))),
            Ok(3),
            "pre-invalidate value discarded"
        );
        assert_eq!(cache.get("m", Arc::new(|| Err("x".into()))), Ok(3));
    }

    #[test]
    fn first_callers_share_one_build() {
        let cache: Arc<SwrCache<u8, u32>> = Arc::new(SwrCache::new(30.0, Arc::new(|| 0.0)));
        let n = Arc::new(AtomicUsize::new(0));
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let (c, n) = (Arc::clone(&cache), Arc::clone(&n));
                std::thread::spawn(move || {
                    c.get(
                        1,
                        Arc::new(move || {
                            n.fetch_add(1, Ordering::SeqCst);
                            std::thread::sleep(std::time::Duration::from_millis(20));
                            Ok(7)
                        }),
                    )
                })
            })
            .collect();
        for h in handles {
            assert_eq!(h.join().expect("thread"), Ok(7));
        }
        assert_eq!(n.load(Ordering::SeqCst), 1);
        assert_eq!(
            cache.get(2, Arc::new(|| Err("boom".into()))),
            Err("boom".into())
        );
    }
}
