//! A query embed bounded by its own deadline, on a detached task (#10194).
//!
//! Why: a query that needed the embedder sidecar spawned waited out the whole
//! spawn — 3-21 s measured, up to the 30 s startup timeout — inside the 30 s
//! query deadline, so a slow spawn answered `408 query_timeout`. A plain
//! `tokio::time::timeout` around the embed would drop the spawn with it
//! (`kill_on_drop` kills the half-started child), so the next query would
//! start over.
//! What: [`CodeIndexer::embed_query_within`] runs the cache-miss embed on a
//! detached task that also fills the query-embed cache, and waits for it at
//! most the deadline. A missed deadline returns [`QueryEmbedDeadline`] and
//! leaves the task running, so the spawn finishes and later queries use it.
//! While a missed embed is still running, later cache misses on the same index
//! degrade at once instead of queueing one more task behind the spawn
//! ([`QueryEmbedGate`]); the gate lapses after [`GATE_STALE_AFTER`] so a hung
//! embed cannot hold an index lexical forever.
//! A query pinned to `stage: semantic` skips both the deadline and the gate
//! ([`CodeIndexer::embed_query_detached`]): it waits on the same kind of
//! detached embed for as long as its own query budget allows.
//! Test: `service::server::tests_10194`, `embedder_supervisor::deadline_tests`,
//! and the unit tests below.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use super::super::{hash_query, CodeIndexer};

/// The env var naming the query-embed deadline in milliseconds.
pub(crate) const QUERY_EMBED_DEADLINE_ENV: &str = "TRUSTY_QUERY_EMBED_DEADLINE_MS";

/// Default query-embed deadline: 5 s (#10194 plan; the sidecar spawns in
/// 3-21 s, so a warm one is far inside it).
pub(crate) const DEFAULT_QUERY_EMBED_DEADLINE_MS: u64 = 5_000;

/// How long an abandoned embed keeps later cache misses lexical before they
/// try again. Above the 30 s startup timeout, below the 120 s call timeout.
pub(crate) const GATE_STALE_AFTER: Duration = Duration::from_secs(60);

/// Parse a deadline value: unset → default, `0` → no deadline (wait as before
/// #10194), malformed → default with a warning.
///
/// Test: `deadline_env_parses_default_zero_and_garbage`.
pub(crate) fn parse_query_embed_deadline(raw: Option<&str>) -> Option<Duration> {
    parse_deadline_ms(
        QUERY_EMBED_DEADLINE_ENV,
        DEFAULT_QUERY_EMBED_DEADLINE_MS,
        raw,
    )
}

/// Parse `env`'s millisecond deadline: unset or blank → `default_ms`, `0` →
/// no deadline, malformed → `default_ms` with a warning naming `env`.
///
/// #10193: shared by the query-embed and the vector-lane deadlines.
/// Test: `deadline_env_parses_default_zero_and_garbage`,
/// `vector_lane_deadline_env_parses_default_zero_and_garbage`.
pub(crate) fn parse_deadline_ms(env: &str, default_ms: u64, raw: Option<&str>) -> Option<Duration> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Some(Duration::from_millis(default_ms));
    };
    match raw.parse::<u64>() {
        Ok(0) => None,
        Ok(ms) => Some(Duration::from_millis(ms)),
        Err(_) => {
            tracing::warn!(
                value = raw,
                "{env} is not a whole number of milliseconds; using {default_ms}"
            );
            Some(Duration::from_millis(default_ms))
        }
    }
}

/// The deadline from [`QUERY_EMBED_DEADLINE_ENV`], read per query.
pub(crate) fn resolve_query_embed_deadline() -> Option<Duration> {
    parse_query_embed_deadline(std::env::var(QUERY_EMBED_DEADLINE_ENV).ok().as_deref())
}

/// A query embed missed its deadline (#10194).
///
/// Why: the reply's `meta.embedder_error` must say why the vector lane is
/// missing and that it is temporary, not "the embedder failed".
#[derive(Debug, thiserror::Error)]
#[error(
    "index '{index_id}': query embed missed its {deadline_ms} ms deadline \
     ({QUERY_EMBED_DEADLINE_ENV}) — {why}; answering from the lexical lane (#10194)"
)]
pub struct QueryEmbedDeadline {
    /// The index the query was sent to.
    pub index_id: String,
    /// The deadline that applied.
    pub deadline_ms: u128,
    /// Why this query did not get a vector.
    pub why: &'static str,
}

/// Abandoned-but-running query embeds on one index (#10194).
///
/// Why: each degraded query would otherwise leave one more detached embed
/// queued behind a spawn that is failing or slow, without bound.
/// What: counts the embeds whose caller gave up and records when the latest
/// was abandoned. [`Self::blocked`] is true while any is outstanding and the
/// latest is younger than [`GATE_STALE_AFTER`].
/// Test: `gate_blocks_while_an_abandoned_embed_runs_and_lapses_when_stale`.
#[derive(Debug, Default)]
pub(crate) struct QueryEmbedGate {
    inner: Mutex<GateState>,
}

#[derive(Debug, Default)]
struct GateState {
    outstanding: usize,
    latest: Option<Instant>,
}

impl QueryEmbedGate {
    fn lock(&self) -> std::sync::MutexGuard<'_, GateState> {
        // A poisoned gate only loses a count; never fail a query over it.
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub(crate) fn blocked(&self, now: Instant) -> bool {
        let g = self.lock();
        g.outstanding > 0
            && g.latest
                .is_some_and(|t| now.saturating_duration_since(t) < GATE_STALE_AFTER)
    }

    fn abandon(&self, now: Instant) {
        let mut g = self.lock();
        g.outstanding += 1;
        g.latest = Some(now);
    }

    fn finish_abandoned(&self) {
        let mut g = self.lock();
        g.outstanding = g.outstanding.saturating_sub(1);
        if g.outstanding == 0 {
            g.latest = None;
        }
    }
}

/// Who still owns one detached embed's outcome.
const WAITING: u8 = 0;
const ABANDONED: u8 = 1;
const DONE: u8 = 2;

/// Settles an abandoned embed's gate bookkeeping when its task ends, however
/// it ends (#10194).
///
/// Why: a panic in the embed, or in the cache lock, unwinds the detached task
/// past the explicit `finish_abandoned` call; `outstanding` would then stay
/// above zero and hold the index lexical until the 60 s expiry.
/// What: dropped by the task on return, panic or cancellation; if the waiter
/// had already abandoned the embed it decrements the gate. `swap` makes it
/// idempotent with the task's own settlement.
/// Test: `a_panicking_embed_clears_the_gate_when_its_task_ends`.
struct TaskEnd {
    owner: Arc<AtomicU8>,
    gate: Arc<QueryEmbedGate>,
}

impl TaskEnd {
    /// Claim the outcome; true when the waiter had abandoned this embed.
    fn settle(&self) -> bool {
        if self.owner.swap(DONE, Ordering::AcqRel) == ABANDONED {
            self.gate.finish_abandoned();
            return true;
        }
        false
    }
}

impl Drop for TaskEnd {
    fn drop(&mut self) {
        self.settle();
    }
}

/// Embed `text` and fill the query-embed cache with the vector.
async fn embed_and_cache(
    pool: Option<Arc<crate::service::embed_pool::EmbedPool>>,
    embedder: &Arc<dyn crate::core::embed::Embedder>,
    text: &str,
    key: u64,
    cache: &Mutex<lru::LruCache<u64, Vec<f32>>>,
) -> Result<Vec<f32>> {
    let result = super::lanes::embed_one(pool, embedder, text).await;
    if let Ok(v) = &result {
        cache
            .lock()
            .expect("query_cache mutex poisoned")
            .put(key, v.clone());
    }
    result
}

impl CodeIndexer {
    /// Embed a query for a caller pinned to the semantic lane (#10194).
    ///
    /// Why: a pinned `stage: semantic` query cannot be answered lexically, so
    /// it takes neither the deadline nor the gate; it waits for the embed up to
    /// the caller's own query budget. Awaiting the embed inline would let that
    /// budget's expiry drop the sidecar spawn (`kill_on_drop`).
    /// What: cache hit → the vector; else the embed runs on a detached task
    /// that fills the cache, and this awaits it with no timeout of its own.
    /// Dropping this future (the query budget expired) leaves the task running.
    /// Test: `a_pinned_semantic_query_waits_out_a_cold_spawn_instead_of_503`.
    pub(crate) async fn embed_query_detached(&self, query: &str) -> Result<Option<Vec<f32>>> {
        let Some(embedder) = self.embedder.clone() else {
            return Ok(None);
        };
        let key = hash_query(query);
        if let Some(v) = self
            .query_cache
            .lock()
            .expect("query_cache mutex poisoned")
            .get(&key)
        {
            return Ok(Some(v.clone()));
        }
        let pool = self.resolve_embed_pool().await;
        let cache = Arc::clone(&self.query_cache);
        let text = query.to_string();
        let vector =
            tokio::spawn(async move { embed_and_cache(pool, &embedder, &text, key, &cache).await })
                .await
                .context("query embed task failed")?
                .context("embed query")?;
        Ok(Some(vector))
    }

    /// Embed a query, waiting at most `deadline` on a cache miss (#10194).
    ///
    /// Why: see the module doc.
    /// What: `None` deadline is [`Self::embed_query`] unchanged. Otherwise:
    /// no embedder → `Ok(None)`; cache hit → the vector; gate blocked →
    /// `Err(QueryEmbedDeadline)` at once; else the embed runs on a detached
    /// task that fills the cache, and this waits for it at most `deadline`.
    /// On expiry it marks the task abandoned and returns
    /// `Err(QueryEmbedDeadline)`; the task logs its own outcome when it ends.
    /// Test: `a_cold_embedder_answers_lexically_within_the_query_embed_deadline`,
    /// `a_slow_spawn_misses_the_deadline_then_serves_the_next_query`.
    pub(crate) async fn embed_query_within(
        &self,
        query: &str,
        deadline: Option<Duration>,
    ) -> Result<Option<Vec<f32>>> {
        let Some(deadline) = deadline else {
            return self.embed_query(query).await;
        };
        let Some(embedder) = self.embedder.clone() else {
            return Ok(None);
        };
        let key = hash_query(query);
        if let Some(v) = self
            .query_cache
            .lock()
            .expect("query_cache mutex poisoned")
            .get(&key)
        {
            return Ok(Some(v.clone()));
        }
        let missed = |why| QueryEmbedDeadline {
            index_id: self.index_id.clone(),
            deadline_ms: deadline.as_millis(),
            why,
        };
        if self.query_embed_gate.blocked(Instant::now()) {
            return Err(missed("an earlier query's embed is still waiting on the embedder").into());
        }

        let pool = self.resolve_embed_pool().await;
        let cache = Arc::clone(&self.query_cache);
        let owner = Arc::new(AtomicU8::new(WAITING));
        let end = TaskEnd {
            owner: Arc::clone(&owner),
            gate: Arc::clone(&self.query_embed_gate),
        };
        let index_id = self.index_id.clone();
        let text = query.to_string();
        let started = Instant::now();
        let mut task = tokio::spawn(async move {
            let result = embed_and_cache(pool, &embedder, &text, key, &cache).await;
            if end.settle() {
                let ms = started.elapsed().as_millis();
                match &result {
                    Ok(_) => tracing::info!(
                        index_id = %index_id,
                        elapsed_ms = ms,
                        "query embed finished after its query degraded; the embedder is \
                         serving again (#10194)"
                    ),
                    Err(e) => tracing::warn!(
                        index_id = %index_id,
                        elapsed_ms = ms,
                        error = %format!("{e:#}"),
                        "query embed failed after its query degraded (#10194)"
                    ),
                }
            }
            result
        });

        let joined = match tokio::time::timeout(deadline, &mut task).await {
            Ok(joined) => joined,
            Err(_) => {
                if owner
                    .compare_exchange(WAITING, ABANDONED, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    self.query_embed_gate.abandon(Instant::now());
                    return Err(missed("the embedder is still starting").into());
                }
                // The task finished between the timer and the claim.
                task.await
            }
        };
        let vector = joined
            .context("query embed task failed")?
            .context("embed query")?;
        Ok(Some(vector))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test: this test.
    #[test]
    fn deadline_env_parses_default_zero_and_garbage() {
        let default = Some(Duration::from_millis(DEFAULT_QUERY_EMBED_DEADLINE_MS));
        assert_eq!(parse_query_embed_deadline(None), default);
        assert_eq!(parse_query_embed_deadline(Some("  ")), default);
        assert_eq!(parse_query_embed_deadline(Some("abc")), default);
        assert_eq!(parse_query_embed_deadline(Some("0")), None);
        assert_eq!(
            parse_query_embed_deadline(Some("750")),
            Some(Duration::from_millis(750))
        );
    }

    /// The vector-lane deadline (#10193) parses by the same rule, with its
    /// own default. Test: this test.
    #[test]
    fn vector_lane_deadline_env_parses_default_zero_and_garbage() {
        use super::super::lanes::{DEFAULT_VECTOR_LANE_DEADLINE_MS, VECTOR_LANE_DEADLINE_ENV};
        let parse = |raw| {
            parse_deadline_ms(
                VECTOR_LANE_DEADLINE_ENV,
                DEFAULT_VECTOR_LANE_DEADLINE_MS,
                raw,
            )
        };
        let default = Some(Duration::from_millis(DEFAULT_VECTOR_LANE_DEADLINE_MS));
        assert_eq!(default, Some(Duration::from_millis(600))); // #10193: fits a 1.5 s reply
        assert_eq!(parse(None), default);
        assert_eq!(parse(Some("1.5s")), default);
        assert_eq!(parse(Some("0")), None);
        assert_eq!(parse(Some(" 250 ")), Some(Duration::from_millis(250)));
    }

    /// Test: this test.
    #[test]
    fn gate_blocks_while_an_abandoned_embed_runs_and_lapses_when_stale() {
        let gate = QueryEmbedGate::default();
        let t0 = Instant::now();
        assert!(!gate.blocked(t0), "an idle gate never blocks");
        gate.abandon(t0);
        gate.abandon(t0);
        assert!(gate.blocked(t0));
        assert!(
            !gate.blocked(t0 + GATE_STALE_AFTER),
            "a hung embed must not hold the index lexical forever"
        );
        gate.finish_abandoned();
        assert!(gate.blocked(t0), "one embed is still outstanding");
        gate.finish_abandoned();
        assert!(!gate.blocked(t0), "the gate clears when every embed ends");
    }

    /// An embedder that outlasts the deadline, then panics.
    struct PanickingEmbedder;

    #[async_trait::async_trait]
    impl crate::core::embed::Embedder for PanickingEmbedder {
        async fn embed(&self, _text: &str) -> Result<Vec<f32>> {
            tokio::time::sleep(Duration::from_millis(300)).await;
            panic!("embedder panicked (#10194 test)");
        }
        async fn embed_batch(&self, _texts: &[&str]) -> Result<Vec<Vec<f32>>> {
            unreachable!("only the single-text path is used")
        }
        fn dimension(&self) -> usize {
            8
        }
    }

    /// A detached embed that panics after its query was abandoned still clears
    /// the gate, so the index is not held lexical until the 60 s expiry.
    ///
    /// Pre-fix the panic skipped `finish_abandoned`, leaving `outstanding` at 1.
    /// Test: this test.
    #[tokio::test]
    async fn a_panicking_embed_clears_the_gate_when_its_task_ends() {
        use crate::core::store::{UsearchStore, VectorStore};
        let tmp = tempfile::tempdir().expect("tempdir");
        let store: Arc<dyn VectorStore> = Arc::new(UsearchStore::new(8).expect("usearch"));
        let embedder: Arc<dyn crate::core::embed::Embedder> = Arc::new(PanickingEmbedder);
        let indexer =
            CodeIndexer::new("panic-embed-10194", tmp.path()).with_components(embedder, store);

        let err = indexer
            .embed_query_within("q", Some(Duration::from_millis(30)))
            .await
            .expect_err("the embed outlasts the deadline");
        assert!(
            err.downcast_ref::<QueryEmbedDeadline>().is_some(),
            "{err:#}"
        );
        assert!(
            indexer.query_embed_gate.blocked(Instant::now()),
            "the abandoned embed holds the gate while it runs"
        );

        let until = Instant::now() + Duration::from_secs(5);
        while indexer.query_embed_gate.blocked(Instant::now()) && Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(
            !indexer.query_embed_gate.blocked(Instant::now()),
            "a task that ended by panic must release the gate"
        );
    }
}
