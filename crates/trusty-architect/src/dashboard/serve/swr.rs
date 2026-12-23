//! `dashboard_media.SwrCache`: the stale-while-revalidate cache of the
//! `/media` and `/briefs` payloads, owned by the server.
//!
//! Why: the media and brief listings walk every doc root (seconds on a
//! cold disk); a page load must not wait for that walk once one exists.
//! What: [`SwrCache::get`] returns a fresh entry; a stale one is returned
//! and rebuilt once on a background thread; a missing one is built in the
//! caller (concurrent first callers share one build through a per-key
//! lock). [`SwrCache::invalidate`] drops everything and discards any
//! rebuild that started before it, so a write never meets a pre-write
//! payload. A failed rebuild keeps the last good value.
//! Test: `swr_cache_serves_stale_and_invalidates` (src/dashboard/serve/tests.rs).

use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type Build<V> = Arc<dyn Fn() -> Result<V, String> + Send + Sync>;

struct Inner<K, V> {
    data: HashMap<K, (V, Instant)>,
    building: HashSet<K>,
    key_locks: HashMap<K, Arc<Mutex<()>>>,
    generation: u64,
}

/// The cache; clone it to share it with a rebuild thread.
pub struct SwrCache<K, V> {
    ttl: Duration,
    inner: Arc<Mutex<Inner<K, V>>>,
}

impl<K, V> Clone for SwrCache<K, V> {
    fn clone(&self) -> Self {
        Self {
            ttl: self.ttl,
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<K, V> SwrCache<K, V>
where
    K: Eq + Hash + Clone + Send + 'static,
    V: Clone + Send + 'static,
{
    /// A cache whose entries go stale after `ttl`.
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            inner: Arc::new(Mutex::new(Inner {
                data: HashMap::new(),
                building: HashSet::new(),
                key_locks: HashMap::new(),
                generation: 0,
            })),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner<K, V>> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Drops every entry; a rebuild already running stores nothing.
    pub fn invalidate(&self) {
        let mut g = self.lock();
        g.data.clear();
        g.generation += 1;
    }

    fn store(&self, key: K, value: V, generation: u64) {
        let mut g = self.lock();
        if g.generation == generation {
            g.data.insert(key, (value, Instant::now()));
        }
    }

    /// The entry for `key`, building it with `build` when needed.
    ///
    /// # Errors
    /// The inline first build failed.
    pub fn get(
        &self,
        key: K,
        build: impl Fn() -> Result<V, String> + Send + Sync + 'static,
    ) -> Result<V, String> {
        let build: Build<V> = Arc::new(build);
        let klock = {
            let mut g = self.lock();
            let generation = g.generation;
            if let Some((v, at)) = g.data.get(&key) {
                let v = v.clone();
                if at.elapsed() >= self.ttl && !g.building.contains(&key) {
                    g.building.insert(key.clone());
                    let me = self.clone();
                    let (k, b) = (key.clone(), Arc::clone(&build));
                    std::thread::spawn(move || {
                        match b() {
                            Ok(v) => me.store(k.clone(), v, generation),
                            Err(e) => tracing::warn!("media cache: rebuild failed: {e}"),
                        }
                        me.lock().building.remove(&k);
                    });
                }
                return Ok(v);
            }
            Arc::clone(g.key_locks.entry(key.clone()).or_default())
        };
        let _held = klock.lock().unwrap_or_else(|p| p.into_inner());
        let generation = {
            let g = self.lock();
            if let Some((v, _)) = g.data.get(&key) {
                return Ok(v.clone());
            }
            g.generation
        };
        let value = build()?;
        self.store(key, value.clone(), generation);
        Ok(value)
    }
}
