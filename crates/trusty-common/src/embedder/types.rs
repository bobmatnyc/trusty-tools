//! Core types, constants, and trait for the shared text-embedding abstraction.
//!
//! Why: extracted from `embedder/mod.rs` to keep each file under the 500-SLOC
//! cap. Putting all non-model types and trait definitions here avoids circular
//! imports with the `FastEmbedder` and `MockEmbedder` implementations.
//! What: `EMBED_DIM`, `DEFAULT_CACHE_CAPACITY`, `DEFAULT_CUDA_GPU_MEM_LIMIT_BYTES`,
//! `CudaOptions`, `ExecutionProvider`, `Embedder` trait, `embed_one`,
//! `resolve_fastembed_cache_dir`, `resolve_cuda_options`,
//! `resolve_expected_provider`, `is_zero_vector`, and — since #7106 — the
//! per-inference batch ceiling (`DEFAULT_EMBED_ONNX_BATCH`,
//! `resolve_embed_onnx_batch`, `embed_in_bounded_batches`) that every
//! `FastEmbedder::embed_batch` caller is funnelled through, and since #9391 its
//! per-call input budget (`EMBED_BATCH_BYTE_BUDGET`, `budgeted_len`).
//! Test: tests in `mod.rs` cover all exported symbols from this file; the
//! #7106 batching primitives are covered by `batching_tests.rs`.

use anyhow::{Context, Result};
use async_trait::async_trait;

/// Output dimension of the all-MiniLM-L6-v2 model.
///
/// Note: both `EmbeddingModel::AllMiniLML6V2` (fp32, the default — see
/// `fast_embedder::resolve_default_embedding_model`) and the INT8-quantised
/// `AllMiniLML6V2Q` (opt-in via `TRUSTY_EMBEDDER_MODEL=int8`, ~23MB vs ~90MB
/// on disk) produce identical 384-dim vectors. Despite the smaller on-disk
/// footprint, INT8 is measurably *slower* on the CPU EP this model actually
/// runs on (~2.1× — its dequant/requant ops are themselves expensive) and
/// less accurate (~0.99 vs ~1.0 mean cosine similarity against a genuine
/// `sentence-transformers` reference) — see issues #3486 / #3493 P0.
pub const EMBED_DIM: usize = 384;

/// Default LRU cache capacity. Picked to be large enough to keep the
/// hot working set of repeat queries in memory but small enough that the
/// cache itself fits well inside L2/L3 on a typical developer machine.
pub const DEFAULT_CACHE_CAPACITY: usize = 256;

/// Default CUDA `gpu_mem_limit` (bytes) — 12 GiB.
///
/// Why: a bare `ort::ep::CUDA::default()` leaves ORT's BFCArena unbounded and
/// defaulting to `kNextPowerOfTwo` growth, so the very first large embedding
/// batch grabs nearly all device VRAM up-front and a 16 GB Tesla T4 OOMs before
/// the second batch (issue #600). Capping the arena at 12 GiB leaves ~4 GiB of
/// headroom for the CUDA context, cuDNN workspaces, and fragmentation on a 16 GB
/// card, which is the empirical sweet spot that removes the need for the
/// `TRUSTY_MAX_BATCH_SIZE=32` workaround while still letting the GPU run a full
/// 512-chunk batch.
/// What: 12 * 1024^3 bytes, used when neither `TRUSTY_GPU_MEM_LIMIT_BYTES` nor
/// `TRUSTY_GPU_MEM_LIMIT_MB` is set.
/// Test: `cuda_options_default_limit` asserts `resolve_cuda_options` returns
/// this value when no env knob is present.
pub const DEFAULT_CUDA_GPU_MEM_LIMIT_BYTES: usize = 12 * 1024 * 1024 * 1024;

/// Resolved CUDA execution-provider tuning, derived purely from the environment.
///
/// Why: the option construction must be unit-testable on a host with no CUDA
/// GPU (and possibly no `embedder-cuda` build at all), so the *values* are
/// resolved by a pure function and only *applied* to `ort::ep::CUDA` behind the
/// feature gate. This keeps the OOM-prevention contract (issue #600) covered by
/// tests that always compile and run.
/// What: carries the `gpu_mem_limit` byte cap to pass to
/// `CUDA::with_memory_limit`. The arena-extend strategy is always
/// `SameAsRequested` (see `build_cuda_provider`), so it is not represented as a
/// field — there is nothing to vary.
/// Test: `cuda_options_*` tests below.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CudaOptions {
    /// Per-process device-memory ceiling handed to ORT's `gpu_mem_limit`.
    pub gpu_mem_limit_bytes: usize,
}

/// Resolve CUDA tuning options from the process environment.
///
/// Why: centralises the `TRUSTY_GPU_MEM_LIMIT_*` knob parsing so both the live
/// EP builder and the unit tests agree on precedence and defaults, and so the
/// VRAM-OOM fix (issue #600) is verifiable without a GPU.
/// What: reads, in precedence order, `TRUSTY_GPU_MEM_LIMIT_BYTES` then
/// `TRUSTY_GPU_MEM_LIMIT_MB` (MB is multiplied by 1024^2). A malformed or
/// non-positive value is ignored and the next source is tried; if neither is
/// usable the default [`DEFAULT_CUDA_GPU_MEM_LIMIT_BYTES`] (12 GiB) is returned.
/// Test: `cuda_options_default_limit`, `cuda_options_bytes_env`,
/// `cuda_options_mb_env`, `cuda_options_bytes_takes_precedence`,
/// `cuda_options_ignores_malformed`.
pub fn resolve_cuda_options() -> CudaOptions {
    let bytes = std::env::var("TRUSTY_GPU_MEM_LIMIT_BYTES")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|n| *n > 0)
        .or_else(|| {
            std::env::var("TRUSTY_GPU_MEM_LIMIT_MB")
                .ok()
                .and_then(|v| v.trim().parse::<usize>().ok())
                .filter(|n| *n > 0)
                .and_then(|mb| mb.checked_mul(1024 * 1024))
        })
        .unwrap_or(DEFAULT_CUDA_GPU_MEM_LIMIT_BYTES);
    CudaOptions {
        gpu_mem_limit_bytes: bytes,
    }
}

/// Resolve the platform/execution-provider-conditional default ORT intra-op
/// thread count for embedder sessions, used when `TRUSTY_ORT_INTRA_THREADS`
/// is unset or unparseable.
///
/// Why: fastembed-rs hardcodes `with_intra_threads(available_parallelism())`
/// on every session it builds, so each embed-pool worker's ORT session spins
/// up one intra-op thread *per logical CPU* by default. On the CUDA
/// deferred-embed path this multi-threaded intra-op barrier deadlocks inside
/// `libonnxruntime` 1.24.2: a couple of workers busy-spin while the rest
/// block forever in `condition_variable::wait`, producing 0 embeddings and an
/// empty HNSW index (code-intelligence #1542, fixed here by PR #1668).
/// Pinning intra-op to a single thread removes the barrier entirely — there
/// is no second worker to wait on — so the pass can never deadlock. But that
/// deadlock only exists on the CUDA execution-provider path (AL2023 Linux +
/// dynamically-loaded ORT, the `embedder-cuda` feature — see
/// `FastEmbedder::init_options`'s CUDA branch): the CoreML/CPU-EP path used
/// everywhere else (Apple Silicon, and any other non-CUDA CPU-only build) has
/// no such barrier, and pinning it to `1` there was an unconditional
/// over-application of the PR #1668 fix that throttled macOS embedding
/// throughput ~3.5× for no safety benefit (issue #3493 P0).
/// What: `1` when the `embedder-cuda` feature is compiled in (the only build
/// variant that can ever register the CUDA EP and hit the PR #1668
/// deadlock); otherwise `std::thread::available_parallelism()` (num_cpus,
/// falling back to `1` if the host cannot report a count), matching
/// fastembed's own per-session default and recovering full CPU-EP/CoreML
/// throughput. Raise the CUDA-feature default only on hosts proven not to hit
/// the ORT barrier bug, via `TRUSTY_ORT_INTRA_THREADS`.
/// Test: `ort_intra_threads_default_pinned_under_cuda_feature` and
/// `ort_intra_threads_default_uses_available_parallelism` in `mod.rs` cover
/// the two build variants.
#[cfg(feature = "embedder-cuda")]
pub fn default_ort_intra_threads() -> usize {
    1
}

/// Non-CUDA (CoreML/CPU-EP) variant of [`default_ort_intra_threads`] — see
/// that function's doc comment (compiled under `feature = "embedder-cuda"`)
/// for the full rationale.
#[cfg(not(feature = "embedder-cuda"))]
pub fn default_ort_intra_threads() -> usize {
    std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1)
}

/// Default ORT inter-op thread count for embedder sessions.
///
/// Why: inter-op parallelism only matters for models with parallelizable
/// branches under `with_parallel_execution(true)`, which the all-MiniLM
/// embedder does not use. Pinning it to `1` keeps the total ORT thread count
/// deterministic (= number of embed-pool workers) instead of
/// workers × CPUs, which is the workers-vs-threads mismatch PR #1668 fixed.
/// Unlike intra-op threads, this default is platform/EP-independent: no
/// build variant benefits from inter-op parallelism here, so it is not
/// gated by the `embedder-cuda` feature.
/// What: `1`, used when `TRUSTY_ORT_INTER_THREADS` is unset or unparseable.
/// Test: `ort_threading_defaults`.
pub const DEFAULT_ORT_INTER_THREADS: usize = 1;

/// Resolved ORT threading tuning for embedder sessions, derived purely from
/// the environment so it is unit-testable on any host.
///
/// Why: the deadlock fix must be verifiable without a CUDA GPU or a real ONNX
/// session, so the knob parsing lives in a pure function and only the *effect*
/// (committing an ORT global thread pool) is applied in `fast_embedder.rs`.
/// What: carries the intra-op / inter-op thread counts and whether intra-op
/// spinning is allowed. These are applied to an ORT *global* thread pool
/// (`ort::init().with_global_thread_pool(..)`) because fastembed does not
/// expose the per-session `SessionBuilder`; committing a global pool makes ORT
/// call `DisablePerSessionThreads`, overriding fastembed's hardcoded
/// per-session `with_intra_threads(N)`.
/// Test: `ort_threading_*` tests below.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OrtThreadingOptions {
    /// Threads used for parallelization *within* a single ORT operator.
    pub intra_threads: usize,
    /// Threads used for parallelization *between* ORT operators.
    pub inter_threads: usize,
    /// Whether ORT worker threads may busy-spin when their queue is empty.
    /// Disabled by default: spinning is the half of the PR #1668 deadlock
    /// that pins two workers at ~70% CPU, and the embed pass is bursty (not a
    /// constant inference stream) so spinning buys nothing here.
    pub allow_spinning: bool,
}

/// Resolve ORT threading options from the process environment.
///
/// Why: centralises the `TRUSTY_ORT_*` knob parsing so the live global-thread-
/// pool builder and the unit tests agree on precedence and defaults, keeping
/// the deadlock fix (PR #1668) verifiable without ORT/CUDA.
/// What: reads `TRUSTY_ORT_INTRA_THREADS` (default: platform/EP-conditional,
/// see [`default_ort_intra_threads`]) and `TRUSTY_ORT_INTER_THREADS` (default:
/// [`DEFAULT_ORT_INTER_THREADS`], always `1`) — both positive integers, with
/// malformed/zero values falling back to their default — and
/// `TRUSTY_ORT_ALLOW_SPINNING` (truthy = `1`/`true`/`yes`/`on`,
/// case-insensitive; anything else, including unset, means spinning stays
/// disabled).
/// Test: `ort_threading_defaults`, `ort_threading_reads_env`,
/// `ort_threading_ignores_malformed`, `ort_threading_spinning_truthy`,
/// `ort_intra_threads_default_pinned_under_cuda_feature`,
/// `ort_intra_threads_default_uses_available_parallelism`.
pub fn resolve_ort_threading_options() -> OrtThreadingOptions {
    fn positive_thread_count(key: &str, default: usize) -> usize {
        std::env::var(key)
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .filter(|n| *n > 0)
            .unwrap_or(default)
    }

    let allow_spinning = std::env::var("TRUSTY_ORT_ALLOW_SPINNING")
        .ok()
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false);

    OrtThreadingOptions {
        intra_threads: positive_thread_count(
            "TRUSTY_ORT_INTRA_THREADS",
            default_ort_intra_threads(),
        ),
        inter_threads: positive_thread_count("TRUSTY_ORT_INTER_THREADS", DEFAULT_ORT_INTER_THREADS),
        allow_spinning,
    }
}

/// Identifier for the execution provider an embedder is actually using.
///
/// Why: callers want to log which backend is active (CPU vs CoreML/Metal vs
/// CUDA) so operators can verify the daemon is GPU-accelerated without a
/// debug log dive.
/// What: a stable, human-friendly tag returned by `FastEmbedder::provider()`.
/// Test: `FastEmbedder::new()` on Apple Silicon should yield `CoreML`; on
/// other platforms it yields `Cpu` (or `Cuda` when the `cuda` feature is on).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionProvider {
    Cpu,
    /// CoreML EP with `MLComputeUnits=ALL` (CPU + GPU + ANE). On Apple
    /// Silicon this allocates from the unified-memory GPU pool and was the
    /// source of the ~72 GB virtual-RSS spike that triggered jetsam SIGKILL
    /// during indexing (issue #24). Retained for completeness but no longer
    /// the default.
    CoreML,
    /// CoreML EP with `MLComputeUnits=CPUAndNeuralEngine`. The Neural Engine
    /// uses dedicated memory, not the GPU unified-memory pool, so this
    /// avoids the 72 GB spike while still delivering ~10× CPU throughput.
    /// New default on Apple Silicon as of trusty-search 0.3.55.
    CoreMLAne,
    Cuda,
    /// Apple `torch.backends.mps` (Metal Performance Shaders) — the device
    /// the opt-in Python/MPS sidecar (`trusty-embedderd-py`, epic #3524)
    /// resolves to on Apple Silicon. Distinct from `CoreML`/`CoreMLAne`
    /// (this crate's own ONNX Runtime CoreML EP): the Python sidecar embeds
    /// via `sentence-transformers`/`torch`, which never touches ONNX
    /// Runtime or the CoreML EP at all — reporting `CoreML` for that path
    /// (the pre-#3493 bug) was actively wrong, not just imprecise.
    Mps,
}

impl ExecutionProvider {
    pub fn as_str(&self) -> &'static str {
        match self {
            ExecutionProvider::Cpu => "CPU",
            ExecutionProvider::CoreML => "CoreML",
            ExecutionProvider::CoreMLAne => "CoreML(ANE)",
            ExecutionProvider::Cuda => "CUDA",
            ExecutionProvider::Mps => "MPS",
        }
    }
}

impl std::fmt::Display for ExecutionProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Predict the execution provider a freshly-constructed [`FastEmbedder`](crate::embedder::FastEmbedder) will
/// resolve, from build cfg + environment alone — without constructing a model.
///
/// Why: issue #604. When `trusty-search` runs the embedder out-of-process (the
/// default lazy stdio sidecar, or a UDS/HTTP remote), the live `Embedder`
/// handle is an RPC adapter whose `provider()` fell through to the trait
/// default `Cpu`, so `GET /health` reported `provider=CPU` even though the
/// sidecar's own startup log said `provider=CUDA`. The sidecar resolves its
/// provider through this crate's [`FastEmbedder::init_options`](crate::embedder::FastEmbedder::init_options); since that
/// resolution is a pure function of build features, platform, and the
/// `TRUSTY_DEVICE` / `TRUSTY_COREML_COMPUTE_UNITS` env vars, the parent can
/// predict the exact same answer and surface it on `/health` without an extra
/// RPC round-trip or any change to the wire protocol.
///
/// What: mirrors the provider-selection branches of `init_options` in the same
/// precedence order — an `embedder-cuda` build yields `Cuda` unless
/// `TRUSTY_DEVICE=cpu` forces `Cpu`; otherwise, on Apple Silicon, CoreML is
/// only predicted when explicitly requested via `TRUSTY_DEVICE=gpu` (issue
/// #3493 P0 part 2 — CoreML is opt-in, not the default; it measurably
/// degraded embedding accuracy, see
/// `default_model_matches_sentence_transformers_reference`), in which case the
/// `CoreML*` tag is derived from `TRUSTY_COREML_COMPUTE_UNITS` (default
/// `CoreMLAne`); every other case — including `TRUSTY_DEVICE` unset or `cpu`
/// — yields `Cpu`. It deliberately does **not** probe whether a CUDA device
/// actually initialises — that runtime fallback is reflected by the
/// in-process path's own `provider()` and, for the sidecar, is reported by
/// the sidecar's startup log.
///
/// Test: `resolve_expected_provider_forces_cpu`,
/// `resolve_expected_provider_default_matches_platform`, and (Apple Silicon)
/// `resolve_expected_provider_coreml_units` below.
pub fn resolve_expected_provider() -> ExecutionProvider {
    #[cfg(feature = "embedder-cuda")]
    {
        let force_cpu = std::env::var("TRUSTY_DEVICE")
            .map(|v| v.eq_ignore_ascii_case("cpu"))
            .unwrap_or(false);
        if force_cpu {
            return ExecutionProvider::Cpu;
        }
        return ExecutionProvider::Cuda;
    }

    #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
    {
        let enable_coreml = std::env::var("TRUSTY_DEVICE")
            .map(|v| v.eq_ignore_ascii_case("gpu"))
            .unwrap_or(false);
        if enable_coreml {
            return match std::env::var("TRUSTY_COREML_COMPUTE_UNITS")
                .ok()
                .as_deref()
                .map(|s| s.trim().to_ascii_lowercase())
                .as_deref()
            {
                Some("all") | Some("cpu_gpu") | Some("cpuandgpu") => ExecutionProvider::CoreML,
                _ => ExecutionProvider::CoreMLAne,
            };
        }
        return ExecutionProvider::Cpu;
    }

    #[allow(unreachable_code)]
    ExecutionProvider::Cpu
}

/// Predict the execution provider the Python/MPS sidecar
/// (`trusty-embedderd-py`, epic #3524) will resolve, from build cfg +
/// environment alone — without constructing a `torch` device or spawning the
/// sidecar.
///
/// Why: issue #3493 P1. The Python sidecar's own device resolver
/// (`trusty_embed_sidecar.model.resolve_device`) picks MPS on Apple Silicon,
/// then CUDA, then CPU — a torch/`sentence-transformers` decision that never
/// touches ONNX Runtime or this crate's CoreML EP at all. Before this fix,
/// the parent's `LazySlotEmbedderAdapter::provider()` (`trusty-search`
/// `commands/start/embedder.rs`) called the ORT-oriented
/// [`resolve_expected_provider`] for *every* stdio-sidecar backend,
/// including the Python one, so `/health` reported `CoreML` for a sidecar
/// that never runs CoreML — the `(Q)` observability bug's provider half
/// (issue #3530 / #3493 P1). This function mirrors the Python resolver in
/// the same precedence order so the parent can predict the correct answer
/// without an RPC round-trip, exactly as [`resolve_expected_provider`] does
/// for the ORT sidecar.
///
/// What: `TRUSTY_DEVICE=cpu` (case-insensitive) forces `Cpu`; otherwise
/// Apple Silicon (`aarch64` + `macos`) yields `Mps` (torch's MPS backend is
/// available on every supported Apple Silicon host); otherwise an
/// `embedder-cuda` build yields `Cuda`; every other host yields `Cpu`. Like
/// [`resolve_expected_provider`], this deliberately does **not** probe
/// whether `torch.backends.mps.is_available()` actually returns `true` at
/// runtime — the sidecar's own startup log is the source of truth for a
/// runtime fallback (e.g. an Apple Silicon host with a torch build that
/// lacks MPS support), matching the existing convention for the ORT
/// prediction function.
///
/// Test: `resolve_expected_python_provider_forces_cpu`,
/// `resolve_expected_python_provider_default_matches_platform` in
/// `provider_tests.rs`.
pub fn resolve_expected_python_provider() -> ExecutionProvider {
    let force_cpu = std::env::var("TRUSTY_DEVICE")
        .map(|v| v.eq_ignore_ascii_case("cpu"))
        .unwrap_or(false);
    if force_cpu {
        return ExecutionProvider::Cpu;
    }

    #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
    {
        return ExecutionProvider::Mps;
    }

    #[cfg(feature = "embedder-cuda")]
    {
        return ExecutionProvider::Cuda;
    }

    #[allow(unreachable_code)]
    ExecutionProvider::Cpu
}

/// Abstraction over embedding backends.
///
/// Why: Decouple consumers from any one model so we can swap in remote APIs,
/// quantised models, or deterministic mocks without changing call sites.
/// What: a single primitive — `embed_batch` — plus a dimension accessor.
/// Single-text callers should use the [`embed_one`] convenience helper.
/// Test: covered by `FastEmbedder` and `MockEmbedder` tests below.
#[async_trait]
pub trait Embedder: Send + Sync {
    /// Embed a batch of texts. Returns one `Vec<f32>` per input, each of
    /// length `self.dimension()`. An empty input batch returns an empty Vec.
    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>>;

    /// Output dimension of the produced embeddings.
    fn dimension(&self) -> usize;

    /// Active ONNX execution provider for this embedder.
    ///
    /// Why: callers (e.g. the trusty-search reindex pipeline) need to pick
    /// provider-appropriate batch sizes — CoreML pre-allocates large GPU/ANE
    /// buffers sized to the full batch tensor shape, so a 512-chunk batch can
    /// inflate unified-memory RSS to 70 GB+ and stack between calls. Exposing
    /// the active provider through the trait lets callers throttle batch size
    /// without re-reading env vars or duplicating provider-detection logic.
    /// What: default impl returns `ExecutionProvider::Cpu`, which is the
    /// correct conservative answer for embedders that do not advertise a
    /// provider (e.g. `MockEmbedder` and any external implementation). The
    /// `FastEmbedder` impl overrides this to return its actual provider.
    /// Test: covered by the public-surface compile check and `MockEmbedder`
    /// trait usage (defaults to `Cpu`).
    fn provider(&self) -> ExecutionProvider {
        ExecutionProvider::Cpu
    }

    /// Longest input, in tokens including special tokens, this embedder
    /// encodes before it truncates.
    ///
    /// Why: #9275 — text past the window is silently dropped from the vector,
    /// so a caller must split long text before embedding it. The window is a
    /// property of the backend, so the backend reports it.
    /// What: default `None` means "unknown": the caller does not chunk.
    /// `FastEmbedder` reports 256, `CandleEmbedder` 128, `MockEmbedder`
    /// whatever its builder set. Feed the value to [`super::chunk_text`].
    /// Test: `default_input_window_is_none`,
    /// `mock_embedder_input_window_is_configurable`,
    /// `fastembed_truncates_at_minilm_window_on_every_model_revision`.
    fn input_window(&self) -> Option<usize> {
        None
    }

    /// Tokenizer that counts tokens the way this embedder truncates, for
    /// [`super::chunk_text`].
    ///
    /// Why: #9275 — the memory pipeline holds a `dyn Embedder` and must split
    /// a long drawer at the window this embedder reports; only the backend
    /// knows which tokenizer it truncates with (Architect ruling Q6: a trait
    /// method, never a downcast).
    /// What: default `Ok(None)` — the caller does not chunk. `FastEmbedder`
    /// returns its cached model tokenizer; a load failure is `Err`, never
    /// `Ok(None)`, so a known window with an unknown tokenizer cannot degrade
    /// to one truncated vector.
    /// Test: `default_chunking_tokenizer_is_none`,
    /// `chunking_mock_reports_window_and_tokenizer`.
    fn chunking_tokenizer(
        &self,
    ) -> std::result::Result<Option<std::sync::Arc<super::ChunkTokenizer>>, super::ChunkError> {
        Ok(None)
    }

    /// The model, dimension and precision this embedder produces (#12271).
    ///
    /// Why: a store stamps it when its vectors are built and compares it at
    /// open, so vectors from another model of the same dimension are seen.
    /// What: default `None` (identity not exposed). `FastEmbedder` reports its
    /// loaded model through [`super::fastembed_identity`].
    /// Test: `default_identity_is_none`, `fastembed_identity_splits_the_int8_suffix`.
    fn identity(&self) -> Option<super::EmbedderIdentity> {
        None
    }
}

/// Convenience helper: embed a single text via `embed_batch` and return the
/// lone vector.
///
/// Why: Most call sites only need one embedding at a time and writing
/// `.embed_batch(&[text]).await?.into_iter().next()` everywhere is noise.
/// What: builds a 1-element batch, calls `embed_batch`, returns the first
/// vector (or errors if the embedder produced nothing).
/// Test: covered indirectly by `mock_embedder_round_trip`.
pub async fn embed_one(embedder: &dyn Embedder, text: &str) -> Result<Vec<f32>> {
    let mut v = embedder.embed_batch(&[text.to_string()]).await?;
    v.pop()
        .context("embedder returned no embedding for non-empty input")
}

/// Resolve the on-disk cache directory used by fastembed for ONNX model
/// downloads.
///
/// Why: fastembed's default cache path is the process-relative
/// `./.fastembed_cache`, and when an explicit `FASTEMBED_CACHE_DIR` env var is
/// not set the library falls back to a `TMPDIR`-derived path during model
/// retrieval. Under macOS launchd the daemon's `TMPDIR` is a sandboxed
/// `/var/folders/.../T/` mount that is **read-only** for the agent's UID,
/// so the very first `TextEmbedding::try_new` call fails with
/// `EROFS: Read-only file system (os error 30)` and the daemon never
/// reaches a ready state (GH #58). Surfacing a single resolver lets every
/// call site (and the launchd plist installer) agree on a writable path.
/// What: returns the first match in this preference order:
///   1. `FASTEMBED_CACHE_DIR` — fastembed's own override, honoured natively
///      by `get_cache_dir()` inside the crate.
///   2. `FASTEMBED_CACHE_PATH` — alternative name documented in our launchd
///      install flow; accepted for forward-compat.
///   3. `$HOME/.cache/fastembed` — XDG-style fallback that is always
///      writable under launchd.
///   4. As a last resort, the system temp dir with a `tracing::warn!`
///      noting the daemon is likely misconfigured.
///
/// Test: `resolve_fastembed_cache_dir_prefers_env_vars` covers (1)–(3).
pub fn resolve_fastembed_cache_dir() -> std::path::PathBuf {
    if let Ok(p) = std::env::var("FASTEMBED_CACHE_DIR")
        && !p.trim().is_empty()
    {
        return std::path::PathBuf::from(p);
    }
    if let Ok(p) = std::env::var("FASTEMBED_CACHE_PATH")
        && !p.trim().is_empty()
    {
        return std::path::PathBuf::from(p);
    }
    if let Some(home) = dirs::home_dir() {
        return home.join(".cache").join("fastembed");
    }
    tracing::warn!(
        "trusty-embedder: neither FASTEMBED_CACHE_DIR nor HOME is set; falling \
         back to TMPDIR-derived cache. This is the likely cause of EROFS errors \
         under launchd — set FASTEMBED_CACHE_DIR in the LaunchAgent plist."
    );
    std::env::temp_dir().join("fastembed")
}

/// Return `true` if every element of `vector` is exactly `0.0`.
///
/// Why: extracted from `FastEmbedder::embed_batch` so the guard can be tested
/// without a live ONNX backend. The guard rejects all-zero ORT output — a
/// zero-initialised output buffer that was never written indicates a silent
/// CUDA EP failure and must not reach the HNSW index.
///
/// What: `iter().all(|&v| v == 0.0)`. The `== 0.0` comparison is INTENTIONAL
/// — an ORT zero-initialised buffer contains exact IEEE 754 zero (+0.0), not
/// a near-zero value. Legitimate embeddings from a working ONNX session always
/// contain at least one non-zero component (the model is trained to produce
/// unit-normalised vectors away from the origin). Using exact equality avoids
/// false positives from legitimate vectors with very small (but non-zero)
/// components.
///
/// Test: `zero_vector_guard_rejects_all_zero_batch` exercises this function
/// directly, so the guard cannot be deleted without a test failure.
pub(crate) fn is_zero_vector(vector: &[f32]) -> bool {
    vector.iter().all(|&v| v == 0.0)
}

/// Texts handed to ONNX in ONE inference call, unless overridden (#7106).
///
/// Why: transformer attention is quadratic in sequence length and linear in
/// batch size, and all-MiniLM-L6-v2 pads a batch to its longest member, up to
/// 512 tokens. One attention-score tensor is therefore
/// `B × heads(12) × 512² × 4 B = B × 12.6 MB`, and ORT keeps roughly three of
/// them live per layer, so fastembed's default `B = 256` reaches ~9.7 GB before
/// hidden states, QKV projections and the FFN are counted. That is how one
/// dream cycle took the daemon to 21.3 GB RSS. The peak is set by the BATCH,
/// not by the corpus — which is why a 141-drawer palace spiked as hard as a
/// 365-drawer one — so bounding `B` bounds it for every caller and every palace.
/// What: `16`, putting that same tensor at ~600 MB while keeping the per-call
/// tokenizer pass, `spawn_blocking` hop and session run amortised. Used when
/// `TRUSTY_EMBED_ONNX_BATCH` is unset or unusable.
/// Test: `embed_onnx_batch_defaults_when_unset`.
pub(crate) const DEFAULT_EMBED_ONNX_BATCH: usize = 16;

/// Bound on `inputs in one ONNX call × the longest one's cost`, in bytes (#9391).
///
/// Why: a batch pads to its longest member, so one long drawer sized every
/// attention tensor of its 16-input batch at up to 512 tokens — the 123–128 MB
/// blocks seen during dream spikes. Truncating inputs would change stored
/// vectors; splitting the batch changes only how many inputs share a call.
/// What: `8192`. With [`EMBED_INPUT_BYTE_CAP`] that keeps a full 16-input call
/// for inputs up to 512 bytes and drops to 4 inputs per call at the 512-token
/// length, a quarter of the pre-#9391 worst case. UTF-8 byte length stands in
/// for token count because the tokenizer runs inside fastembed.
/// Test: `long_inputs_split_under_the_byte_budget`.
pub(crate) const EMBED_BATCH_BYTE_BUDGET: usize = 8192;

/// The most one input can cost against [`EMBED_BATCH_BYTE_BUDGET`] (#9391).
///
/// Why: fastembed truncates at 512 tokens, about 2 KiB of English, so the
/// tensor stops growing there and a longer input must not cost more.
pub(crate) const EMBED_INPUT_BYTE_CAP: usize = 2048;

/// How many leading `inputs` one ONNX call takes (#9391).
///
/// Why: see [`EMBED_BATCH_BYTE_BUDGET`].
/// What: the longest prefix of at most `batch` inputs whose count times its
/// largest per-input cost (byte length clamped to `1..=EMBED_INPUT_BYTE_CAP`)
/// stays within the budget. Never less than 1, so an input over the budget on
/// its own still gets a call. Inputs are not reordered or altered.
/// Test: `long_inputs_split_under_the_byte_budget`.
pub(crate) fn budgeted_len(inputs: &[String], batch: usize) -> usize {
    let mut taken = 0usize;
    let mut widest = 0usize;
    for input in inputs.iter().take(batch.max(1)) {
        let next_widest = widest.max(input.len().clamp(1, EMBED_INPUT_BYTE_CAP));
        if taken > 0 && (taken + 1).saturating_mul(next_widest) > EMBED_BATCH_BYTE_BUDGET {
            break;
        }
        widest = next_widest;
        taken += 1;
    }
    taken.max(1)
}

/// Resolve the per-inference ONNX batch bound from the process environment.
///
/// Why: how much transient memory a host can spare is host-specific — a large
/// workstation may want the throughput of a bigger batch, a small VM a smaller
/// one — so the #7106 ceiling has to be tunable without a rebuild.
/// What: reads `TRUSTY_EMBED_ONNX_BATCH` as a positive integer. Unset resolves
/// silently to [`DEFAULT_EMBED_ONNX_BATCH`]; a malformed or zero value resolves
/// to the same default and warns, because a knob the operator set deliberately
/// and got wrong must not fail silently.
/// Test: `embed_onnx_batch_defaults_when_unset`, `embed_onnx_batch_reads_env`,
/// `embed_onnx_batch_defaults_on_garbage`, `embed_onnx_batch_defaults_on_zero`.
pub(crate) fn resolve_embed_onnx_batch() -> usize {
    let Ok(raw) = std::env::var("TRUSTY_EMBED_ONNX_BATCH") else {
        return DEFAULT_EMBED_ONNX_BATCH;
    };
    match raw.trim().parse::<usize>() {
        Ok(n) if n > 0 => n,
        _ => {
            tracing::warn!(
                "trusty-embedder: TRUSTY_EMBED_ONNX_BATCH={raw:?} is not a positive \
                 integer; falling back to {DEFAULT_EMBED_ONNX_BATCH}"
            );
            DEFAULT_EMBED_ONNX_BATCH
        }
    }
}

/// Feed `inputs` to `embed_chunk` in slices of at most `batch`, concatenating
/// the results in input order. #9391: a slice also stays within
/// [`EMBED_BATCH_BYTE_BUDGET`] (see [`budgeted_len`]).
///
/// Why (#7106): this is the choke point that bounds the ONNX peak for EVERY
/// caller. Bounding it in each caller instead leaves the next caller to
/// rediscover the problem, and does not help where a caller cannot know the
/// model's padding behaviour. Doing our own chunking rather than relying on
/// fastembed's `batch_size` argument alone matters for a second reason:
/// `TextEmbedding::transform` collects every internal batch's raw ORT output
/// before exporting any of it, so its own chunking bounds the attention tensor
/// but still accumulates one hidden-state tensor per chunk across the whole
/// call. Chunking here keeps only the finished 384-float vectors between calls.
/// What: walks `inputs` in [`budgeted_len`]-sized slices, hands each slice and the ceiling itself
/// to `embed_chunk`, and appends what comes back. The ceiling travels alongside
/// the slice because fastembed needs it as an explicit `Some(batch_size)`;
/// passing the ceiling rather than the slice length keeps it `>= texts.len()`,
/// which is what stops a dynamically-quantised model
/// (`TRUSTY_EMBEDDER_MODEL=int8`) from rejecting a batched call outright. A
/// chunk that errors, or returns the wrong number of vectors, fails the whole
/// call — a partial result would be silently mis-aligned with its inputs. A
/// `batch` of `0` is clamped to `1` so a bad caller cannot loop forever.
/// Test: `bounded_batches_never_exceed_the_ceiling`,
/// `bounded_batches_preserve_input_order_and_count`,
/// `a_short_input_still_makes_one_call`, `an_empty_input_makes_no_call`,
/// `a_mid_batch_error_fails_the_whole_call`,
/// `a_short_chunk_result_fails_the_whole_call`.
pub(crate) fn embed_in_bounded_batches<F>(
    inputs: &[String],
    batch: usize,
    mut embed_chunk: F,
) -> Result<Vec<Vec<f32>>>
where
    F: FnMut(&[String], usize) -> Result<Vec<Vec<f32>>>,
{
    let batch = batch.max(1);
    let mut out: Vec<Vec<f32>> = Vec::with_capacity(inputs.len());
    let mut rest = inputs;
    while !rest.is_empty() {
        // #9391: the budget can shorten a slice; it never reorders or edits one.
        let (chunk, tail) = rest.split_at(budgeted_len(rest, batch));
        rest = tail;
        let vectors = embed_chunk(chunk, batch)?;
        if vectors.len() != chunk.len() {
            anyhow::bail!(
                "embed call returned {} vectors for a batch of {}",
                vectors.len(),
                chunk.len()
            );
        }
        out.extend(vectors);
    }
    Ok(out)
}
