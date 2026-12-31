//! Process-wide shared embedder singleton for the memory retrieval layer.
//!
//! Why: Extracted from retrieval/mod.rs to keep each file under the 500-SLOC
//! cap (#607). Owns the `SHARED_EMBEDDER` OnceCell and the helpers that
//! initialise or pre-seed it.
//! What: `SHARED_EMBEDDER` static, `shared_embedder()` async resolver,
//! `seed_shared_embedder_with_mock()` test helper.
//! Test: `shared_embedder_is_singleton` in retrieval::tests.

use super::handle::PalaceHandle;
use crate::engine::EngineError;
use crate::engine::embed::{Embedder, FastEmbedder};
use crate::engine::timeouts;
use anyhow::Context;
use std::sync::Arc;
use tokio::sync::OnceCell;

/// Process-wide shared embedder (type-erased).
///
/// Why: `FastEmbedder::new()` loads a ~90 MB ONNX session — creating one per
/// call (as the previous `recall_with_default_embedder` / `remember` /
/// dream `dedup_pass` did) blew memory to multiple GB and forked dozens of
/// model instances. Issue #57. Typed as `dyn Embedder` so tests can seed the
/// cell with `MockEmbedder` before any ONNX download occurs (issue #850).
/// What: A `tokio::sync::OnceCell` initialised on first use and shared by every
/// caller that lacks a context-supplied embedder. Concurrent first-use races
/// collapse to a single load. Tests call `seed_shared_embedder_with_mock()`
/// before any `shared_embedder()` call to avoid HuggingFace downloads in CI.
/// Test: `shared_embedder_is_singleton` confirms two calls return the same
/// `Arc` pointer.
pub(super) static SHARED_EMBEDDER: OnceCell<Arc<dyn Embedder + Send + Sync>> =
    OnceCell::const_new();

/// Resolve (or initialise) the process-wide shared embedder.
///
/// Why: Centralising fallback embedder construction guarantees at most one
/// ONNX session per process — critical for the daemon footprint (issue #57).
/// Issue #906: `FastEmbedder::new()` can take 30-120 s on a CoreML cold-compile
/// or a CUDA warm-up — without a timeout the first `memory_remember` or
/// `memory_recall` call blocks indefinitely. Wrapping in
/// `tokio::time::timeout` turns the hang into an explicit error that the
/// caller (and the daemon) can surface to the user. Issue #2111: on some
/// Apple Silicon hosts the CoreML EP init inside `FastEmbedder::new()` does
/// not just run long — it hangs indefinitely with the OS thread blocked and
/// no cancellation point, so this `tokio::time::timeout` only abandons the
/// *future*; a naive retry from `get_or_try_init` on every subsequent caller
/// (e.g. each ~5-minute dream cycle) would otherwise leak one more
/// permanently blocked blocking-pool thread per retry. The fix lives one
/// layer down, in `FastEmbedder::try_new_bounded`
/// (`trusty_common::embedder::fast_embedder`): it bounds the CoreML attempt itself
/// (default 60 s, well inside this function's 180 s default) and
/// auto-falls-back to CPU, remembering the hang process-wide via
/// `COREML_KNOWN_BAD` so CoreML is never attempted again this process. That
/// means `FastEmbedder::new()` now succeeds (on CPU) well within this
/// timeout in the common case — `get_or_try_init` here does not need to
/// retry at all — and even in the pathological case of a misconfigured
/// (too-short) outer timeout, at most one extra thread can leak before the
/// inner bound fires and poisons the cache, not an unbounded number.
/// What: Returns a clone of the shared `Arc<dyn Embedder + Send + Sync>`,
/// initialising it on first call via `FastEmbedder::new()`. The init is
/// bounded by `TRUSTY_EMBEDDER_INIT_TIMEOUT_SECS` (default 180 s). In test
/// builds, callers should first call `seed_shared_embedder_with_mock()` so
/// the cell is pre-populated with `MockEmbedder` and no model download is
/// attempted. A failed or timed-out init is `EngineError::Embed` (#9278).
/// Test: `shared_embedder_is_singleton`; the `Embed` mapping by
///       `an_embedder_init_failure_is_engine_error_embed` (via `init_in`); the
///       CoreML hang auto-recovery decision logic is covered by the
///       `decide_fallback` unit tests in `embedder::fast_embedder`.
pub async fn shared_embedder() -> Result<Arc<dyn Embedder + Send + Sync>, EngineError> {
    init_in(
        &SHARED_EMBEDDER,
        timeouts::embedder_init_timeout(),
        || async {
            let e = FastEmbedder::new()
                .await
                .context("init shared FastEmbedder")?;
            Ok::<Arc<dyn Embedder + Send + Sync>, anyhow::Error>(Arc::new(e))
        },
    )
    .await
}

/// Resolve `cell`, running `init` under `timeout` when it is still empty.
///
/// Why (#9278 T3c-2): `SHARED_EMBEDDER` is process-wide and tests seed it, so
/// no test could reach the init-failure arm of [`shared_embedder`]. Taking the
/// cell and the init as arguments lets a test drive that arm with a local cell
/// and a failing init, offline, and pin the mapping to `EngineError::Embed`.
/// What: `get_or_try_init` with `init` bounded by `timeout`; a failed or
/// timed-out init is `EngineError::Embed` with the whole chain's text.
/// Test: `an_embedder_init_failure_is_engine_error_embed`,
/// `an_embedder_init_timeout_is_engine_error_embed`.
pub(super) async fn init_in<F, Fut>(
    cell: &OnceCell<Arc<dyn Embedder + Send + Sync>>,
    timeout: std::time::Duration,
    init: F,
) -> Result<Arc<dyn Embedder + Send + Sync>, EngineError>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<Arc<dyn Embedder + Send + Sync>>>,
{
    cell.get_or_try_init(|| async {
        tokio::time::timeout(timeout, init()).await.map_err(|_| {
            anyhow::anyhow!(
                "FastEmbedder cold init timed out after {:?} (issue #906); \
                     increase TRUSTY_EMBEDDER_INIT_TIMEOUT_SECS if the model \
                     needs more time on this host",
                timeout
            )
        })?
    })
    .await
    .cloned()
    // #9278 T3c-2: typed for callers outside the crate.
    .map_err(EngineError::embed)
}

/// Whether the process-wide shared embedder has been initialised.
///
/// Why (#4836): a daemon's readiness flag is a latch written by a single
/// startup warm-up attempt, so it can say `Warming` long after the embedder has
/// in fact initialised. Callers that degrade on that flag alone served a
/// query-independent recall fallback for the daemon's whole life. This lets such
/// a caller check the embedder itself before degrading — and it must not force
/// a cold init, or the check would reintroduce exactly the startup stall the
/// degraded path exists to avoid.
/// What: `OnceCell::initialized()` on `SHARED_EMBEDDER`. Cheap and lock-free;
/// monotonic (never returns `true` then `false`).
/// Test: `shared_embedder_initialized_flips_after_seeding`.
pub fn shared_embedder_initialized() -> bool {
    SHARED_EMBEDDER.initialized()
}

/// The shared embedder when it is loaded; it never loads one (#14232).
///
/// Why: `memory.health` names the model that answers, not the one configured,
/// and must stay cheap.
/// Test: `health_names_the_loaded_model_and_loads_none`.
#[cfg(feature = "server")]
pub(crate) fn shared_embedder_if_loaded() -> Option<Arc<dyn Embedder + Send + Sync>> {
    SHARED_EMBEDDER.get().cloned()
}

/// Pre-seed the shared embedder with a `MockEmbedder` for offline tests.
///
/// Why: CI environments cannot download the ~23 MB ONNX model from HuggingFace
/// without hitting HTTP 429 rate limits. Calling this before any `remember` /
/// `recall` / `dream_cycle` operation in tests avoids the download entirely by
/// pre-populating the process-wide `SHARED_EMBEDDER` cell with a deterministic
/// hash-based mock (issue #850 — mirrors the fix applied to trusty-agents in #813).
/// What: Attempts `OnceCell::set` with a 384-dim `MockEmbedder`. Idempotent
/// — if the cell was already set (by an earlier test in the same process), the
/// call is a silent no-op; the first caller wins.
/// Test: All memory-core tests that exercise the embedding path call this at
/// the start of their body; `shared_embedder_is_singleton` verifies ptr-eq.
#[cfg(any(test, feature = "embedder-test-support"))]
pub fn seed_shared_embedder_with_mock() {
    use trusty_common::embedder::MockEmbedder;
    let mock: Arc<dyn Embedder + Send + Sync> = Arc::new(MockEmbedder::new(384));
    // `set` returns Err if already initialised — that is the desired no-op.
    let _ = SHARED_EMBEDDER.set(mock);
}

/// Pre-seed the shared embedder with a caller-built embedder.
///
/// Why: #9275 — an integration test of the chunked pipeline needs a chunking
/// embedder behind `shared_embedder()`, which [`seed_shared_embedder_with_mock`]
/// cannot supply.
/// What: `OnceCell::set`; a no-op when the cell is already set (first caller
/// wins), exactly like the mock seeder.
/// Test: `needle_in_the_last_chunk_is_recalled_at_rank_1` seeds with it.
#[cfg(any(test, feature = "embedder-test-support"))]
pub fn seed_shared_embedder_with(embedder: Arc<dyn Embedder + Send + Sync>) {
    let _ = SHARED_EMBEDDER.set(embedder);
}

/// The vector of `query`, or `None` when the embedder gave none.
///
/// Why (#14232): exact lookup scores by the same vector as the lane beside it,
/// so a recall embeds its question once.
pub(super) async fn embed_query(
    handle: &PalaceHandle,
    embedder: &dyn Embedder,
    query: &str,
) -> anyhow::Result<Option<Vec<f32>>> {
    // #12271: a palace opened before the embedder was ready is checked here.
    handle.ensure_embedder_identity(embedder);
    let embeddings = embedder.embed_batch(&[query.to_string()]).await?;
    Ok(embeddings.into_iter().next())
}
