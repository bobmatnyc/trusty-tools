//! Shared state and live event types for the trusty-search HTTP daemon.
//!
//! Why: `SearchAppState` (wrapped in `Arc`) is the single shared object
//! injected into every axum handler. `DaemonEvent` is the broadcast-channel
//! enum pushed to SSE dashboard subscribers.
//! What: struct definition + builder methods; see also `state_impl.rs` for
//! the full `impl` block.
//! Test: see `../tests` and the handler test modules.
use arc_swap::ArcSwapOption;
use dashmap::DashMap;
use serde::Serialize;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::{broadcast, watch, OnceCell, RwLock};
use trusty_common::{ChatProvider, LocalModelConfig};

use crate::core::{
    embed::Embedder,
    registry::{IndexId, IndexRegistry},
};
use crate::service::lazy_loader::ColdIndexStore;
use crate::service::reindex::ReindexProgress;

/// Live daemon events pushed to dashboard subscribers via the `/status/stream`
/// SSE feed.
///
/// Why: Mirrors the trusty-memory broadcast-channel pattern — a single tagged
/// enum fanned out to every connected browser tab so the UI updates without
/// per-tab polling.
/// What: Tagged-enum (snake_case) serialised as `{"type": "status_changed",
/// ...fields}`. Only `StatusChanged` exists today; new variants (e.g.
/// `IndexCreated`, `ReindexCompleted`) plug in here without touching the
/// handler.
/// Test: subscribe to `/status/stream`, wait > 2s, parse a `status_changed`
/// frame and assert the four fields are present.
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DaemonEvent {
    StatusChanged {
        indexes: u64,
        total_chunks: u64,
        uptime_secs: u64,
        version: String,
    },
    /// Emitted by `POST /indexes` when a brand-new index is registered.
    ///
    /// Why: The dashboard's "Recent indexes" table is populated by a one-shot
    /// `GET /indexes` fan-out at mount time; without a push event a user
    /// running `trusty-search index <path>` would have to refresh the page to
    /// see the new index. Emitting a tagged event lets the SPA call
    /// `refreshIndexes()` immediately.
    /// What: `{"type":"index_registered","id":"<index-id>"}`.
    /// Test: subscribe to `/status/stream`, `POST /indexes`, assert an
    /// `index_registered` frame with the matching id arrives.
    IndexRegistered { id: String },
    /// Emitted by `DELETE /indexes/:id` when an index is actually evicted.
    ///
    /// Why: Same rationale as `IndexRegistered` — keep dashboards reactive
    /// without page refreshes.
    /// What: `{"type":"index_removed","id":"<index-id>"}`.
    /// Test: register → delete, subscribe before delete, assert an
    /// `index_removed` frame arrives.
    IndexRemoved { id: String },
}

/// The transports a daemon serves, as `search.health` and `GET /health` report
/// them (#9030).
///
/// Why: ADR-0032 moves clients onto the Unix socket and #6285 retires the TCP
/// listener, so a dashboard that hardcodes a port or URL goes stale. Only the
/// daemon knows which listeners it bound.
/// What: `socket_path` is the path the RPC socket bound; `http_addr` is the
/// `host:port` the HTTP listener bound. `None` means that listener is not
/// bound, never a guessed default. Both keys always serialise, as `null` when
/// unset — the `{socket_path: string|null, http_addr: string|null}` shape
/// trusty-console's `ui-search/src/lib/transport.js` reads. #9214:
/// `http_addr` is `None`: the daemon binds no HTTP listener.
/// Test: `run_daemon_health_reports_the_transport_it_bound`,
/// `run_daemon_serves_only_the_socket`,
/// `health_reports_a_null_transport_when_no_listener_was_bound`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct DaemonTransport {
    /// Path of the bound Unix RPC socket.
    pub socket_path: Option<String>,
    /// Address of the bound HTTP listener, `host:port`.
    pub http_addr: Option<String>,
}

/// Shared state injected into every axum handler.
///
/// `#[non_exhaustive]` (#767): this struct gains fields regularly — `#767` added
/// `allowlist_paths`, `#2717` added `registry_path_override` — and each one was a
/// breaking change purely because an external struct literal could name every
/// field. Taken here alongside the `allowlist_paths` break that already forces
/// `0.46.0 → 0.47.0`, so the NEXT field costs nothing. Construct with
/// [`SearchAppState::new`] plus the `with_*` builders.
#[derive(Clone)]
#[non_exhaustive]
pub struct SearchAppState {
    pub registry: IndexRegistry,
    /// The machine-size band this daemon is running on (#6820, read here by
    /// #6821).
    ///
    /// Why: total RAM costs a `sysctl` spawn on macOS, and two per-request /
    /// per-tick callers now need the tier — `/health` and the residency sweep,
    /// both of which resolve `TRUSTY_MAX_RESIDENT_INDEXES`'s tier-scaled
    /// default. Resolving it once per state is the same idiom
    /// [`Self::query_limiter`] uses; re-detecting it per poll would spawn a
    /// process on a hot endpoint.
    /// What: `MachineBudget::detect().tier`, resolved in
    /// [`SearchAppState::new`]. A hardware fact, so it is fixed for the
    /// process; the env vars layered on top of it are still read per call.
    /// Test: `health_reports_the_resident_index_cap_and_its_source`.
    pub machine_tier: trusty_common::machine_tier::MemoryTier,
    /// The ONE admission limiter gating the interactive query surface
    /// (#6285 slice 3).
    ///
    /// Why here rather than a local in a method: a limiter built per method
    /// would give each its own N permits — the daemon would admit a multiple
    /// of N concurrent searches while reporting
    /// `TRUSTY_MAX_CONCURRENT_REQUESTS=N`. That is the #2845 storm the
    /// limiter exists to stop.
    /// What: `ConcurrencyLimiter::from_env`, resolved once per state. Every
    /// socket query method admits through it; none builds its own.
    /// Test: `queries_are_refused_when_the_shared_limiter_is_saturated`.
    pub query_limiter: Arc<crate::service::concurrency::ConcurrencyLimiter>,
    /// The ONE interactive-query deadline the socket applies (#6285 slice 3).
    ///
    /// Why: same reasoning as [`Self::query_limiter`] — a search with no
    /// deadline hangs forever against a stalled embedder (#907).
    /// What: `QueryTimeoutConfig::from_env`, resolved once per state.
    /// Test: `a_query_that_outlasts_the_deadline_reports_the_same_refusal_on_both_transports`.
    pub query_timeout: Arc<crate::service::query_timeout::QueryTimeoutConfig>,
    /// The `search.file.get` limiter (#9029), separate from
    /// [`Self::query_limiter`] so file reads never take a search's slot.
    ///
    /// Why: each call can hold a blocking-pool thread through two git runs of
    /// up to 10 s each; unbounded, a burst would drain that pool.
    /// What: `FILE_GET_MAX_CONCURRENT` (8) permits, taken with `try_acquire`
    /// so a full limiter refuses at once.
    /// Test: `file_get_is_refused_busy_when_its_limiter_is_full`.
    pub file_get_limiter: Arc<tokio::sync::Semaphore>,
    /// Cold index store for lazy warm-boot (issue #993).
    ///
    /// Why: when `TRUSTY_WARMBOOT_MAX_INDEXES` limits eager warm-boot, the
    /// remaining indexes are parked here instead of being loaded at startup.
    /// `get_or_load_index` checks this store on any 404 from the hot registry;
    /// a hit triggers an on-demand restore within `cold_reload_timeout()`.
    /// What: empty (default) until `restore_indexes` populates it from the
    /// "cold" slice of `select_warmboot_entries`. Backed by `DashMap` so
    /// concurrent access from multiple handlers is safe.
    /// Test: `cold_store_register_and_contains` in `lazy_loader` unit tests;
    /// `health_surfaces_warmboot_summary` verifies `indexes_lazy` is reported.
    pub cold_store: Arc<ColdIndexStore>,
    /// Per-index reindex progress (live counters + SSE replay buffer). Started
    /// by `POST /indexes/:id/reindex`, consumed by
    /// `GET /indexes/:id/reindex/stream`. Lazily populated.
    pub reindex_progress: Arc<DashMap<IndexId, Arc<ReindexProgress>>>,
    /// Issue #120: per-index timestamp of the most recent reindex that
    /// aborted at the memory limit. Used by `reindex_report` to apply a
    /// cooldown (`TRUSTY_REINDEX_COOLDOWN_SECS`, default 300 s) before
    /// honouring another reindex request — re-running immediately would
    /// hit the same limit and produce a tight loop.
    ///
    /// Why: when a reindex aborts at the memory limit, some files have no
    /// content-hash entry yet, so a follow-up reindex sees them as "new"
    /// and re-processes them — hitting the limit again. The cooldown gives
    /// operators time to lower batch size / raise the limit before another
    /// attempt.
    /// What: written by `spawn_reindex_with_cleanup` when `mem_limit_hit`
    /// is true; read by `reindex_report` before queuing.
    /// Test: covered by `reindex_handler_rejects_within_cooldown` in
    /// `src/service/server.rs#tests`.
    pub last_reindex_aborted_at: Arc<DashMap<IndexId, std::time::Instant>>,
    /// Process-wide embedder shared across every index so the (expensive)
    /// fastembed ONNX session is initialized once. `None` keeps the daemon
    /// in BM25-only mode — useful for tests that don't want to download the
    /// model. The vector dimensionality is read from the embedder.
    pub embedder: Option<Arc<dyn Embedder>>,
    /// Mutable embedder slot used by the deferred-init flow: the daemon binds
    /// its HTTP port immediately, then a background task loads the fastembed
    /// model and writes it here before flipping `embedder_ready` to `true`.
    ///
    /// Why: ONNX/CoreML model loading takes 15–30 s on first run, but the
    /// outer `Option<Arc<dyn Embedder>>` is captured by reference in many
    /// places. A separate `Arc<RwLock<…>>` lets the init task replace the
    /// value once without rewriting handler signatures.
    /// Test: start daemon; `/health` returns `embedder: "initializing"` for a
    /// few seconds, then flips to `"ready"`.
    pub embedder_slot: Arc<RwLock<Option<Arc<dyn Embedder>>>>,
    /// Watch channel signalling embedder readiness. Handlers that need the
    /// embedder (search, create_index in hybrid mode, index-file) check
    /// `*embedder_ready.borrow()` and return `503 Service Unavailable` until
    /// the value flips to `true`.
    ///
    /// Why: lets `trusty-search index` and `trusty-search start` connect to
    /// the daemon within ~1 s instead of waiting 15–30 s for the embedder to
    /// finish loading. Callers can poll `/health` (cheap) or just hit the
    /// real endpoint and retry on 503.
    /// Test: start daemon; `POST /indexes` immediately returns 503 with
    /// `{"error":"embedder initializing"}`; after a few seconds the same call
    /// succeeds.
    pub embedder_ready: watch::Receiver<bool>,
    /// Sender half of the readiness watch, held by the AppState so the
    /// background embedder-init task can flip readiness from `false` to
    /// `true` once `FastEmbedder::new()` completes.
    ///
    /// Why: kept inside the state (rather than handed off as a free variable)
    /// so test code constructing a fresh `SearchAppState` doesn't have to
    /// thread a sender through every helper. The Arc lets `start.rs` clone
    /// it into the background task.
    pub embedder_ready_tx: Arc<watch::Sender<bool>>,
    /// Last error message captured by the embedder background-init task, or
    /// `None` when init is still in flight or succeeded.
    ///
    /// Why (issue #121): on Intel Xeon AVX-512 hosts, `ort-2.0.0-rc.12`'s
    /// CPU session init can block forever — the daemon stays alive but every
    /// `POST /indexes` hangs (or returns "initializing" indefinitely). With
    /// no visible error, operators waste hours debugging. Surfacing the
    /// init-task error here lets `/health` report `embedder: "error"` with a
    /// human-readable message and lets `POST /indexes` fail fast with a 503
    /// instead of dangling forever.
    /// What: an `Arc<RwLock<Option<String>>>` set by `install_embedder_error`
    /// when `build_embedder()` returns `Err`, or when the init task times out.
    /// Test: `health_reports_embedder_error_when_init_fails` verifies the
    /// `/health` response includes `embedder: "error"` and an `embedder_error`
    /// string after the init task sets an error.
    pub embedder_error: Arc<RwLock<Option<String>>>,
    /// The listeners this daemon bound, reported by `search.health` (#9030).
    /// Default (both `None`) until `run_daemon` stamps it.
    pub transport: DaemonTransport,
    /// Monotonic timestamp captured when the AppState was constructed.
    /// Used to compute `uptime_secs` in the `/health` response (issue #34).
    pub started_at: Instant,
    /// Local-model (Ollama / LM Studio / llama.cpp server) configuration loaded
    /// from `~/.trusty-search/config.toml`. Drives `auto_detect_local_provider`
    /// and the `/api/chat/providers` payload.
    pub local_model: LocalModelConfig,
    /// OpenRouter model id (loaded from config; default
    /// `anthropic/claude-haiku-4.5`). Used by the OpenRouter fallback provider.
    pub openrouter_model: String,
    /// OpenRouter API key resolved at startup. May be empty when the user
    /// only configured a local model; the chat handler returns 503 in that case.
    pub openrouter_api_key: String,
    /// `[search]` lexical-lane defaults from `config.toml` (#9258); a
    /// per-query value wins. Default: ripgrep lane on, no lexical limit.
    pub lexical_defaults: crate::core::indexer::LexicalLaneDefaults,
    /// Lazily-initialised active chat provider. Auto-detection happens on the
    /// first chat call and the result is cached for the daemon's lifetime.
    pub chat_provider: Arc<OnceCell<Option<Arc<dyn ChatProvider>>>>,
    /// Broadcast sender for live `DaemonEvent` pushes to SSE subscribers.
    ///
    /// Why: Lets the periodic status-ticker (and any future mutating handler)
    /// emit events that every connected dashboard receives instantly. Mirrors
    /// the trusty-memory pattern: cap of 128 buffers transient slow readers;
    /// if a receiver lags it gets `RecvError::Lagged` and we emit a `lag` frame.
    /// What: A `tokio::sync::broadcast::Sender<DaemonEvent>` wrapped in `Arc`
    /// so it's cheap to clone across the AppState.
    /// Test: `emit_propagates_to_subscriber` verifies a subscriber observes
    /// the emitted event.
    pub events: Arc<broadcast::Sender<DaemonEvent>>,
    /// In-memory ring buffer of recent tracing log lines, fed by the
    /// `LogBufferLayer` wired into the subscriber at daemon startup.
    ///
    /// Why (issue #35): the `GET /logs/tail` endpoint serves the last N log
    /// lines so operators can inspect a running daemon without tailing a file
    /// or restarting with a different `RUST_LOG`. The buffer must be shared
    /// between the tracing layer (writer) and the HTTP handler (reader).
    /// What: a cheap `Arc`-backed clone of the same buffer the subscriber
    /// writes to. Defaults to an empty buffer for test states that never
    /// install the layer.
    /// Test: `logs_tail_returns_recent_lines` pushes lines then GETs them.
    pub log_buffer: trusty_common::log_buffer::LogBuffer,
    /// Most recent on-disk footprint of every registered index store, in bytes.
    ///
    /// Why (issue #35): `GET /health` reports `disk_bytes` (redb + usearch +
    /// snapshot files). Walking the directory tree on every health request
    /// would make a 2 s health poll do unbounded I/O; instead a background
    /// task recomputes it every 60 s and stores the result here so the
    /// handler reads it lock-free.
    /// What: an `AtomicU64` updated by the task `spawn_daemon_tickers` starts.
    /// #12652: the sum over `indexes.toml` rows of both storage layouts, not a
    /// walk of the data dir. `0` until the first pass completes.
    /// Test: `health_includes_resource_fields`,
    /// `disk_size_ticker_skips_unregistered_data_dir_content`.
    pub disk_bytes: Arc<std::sync::atomic::AtomicU64>,
    /// Per-process RSS + CPU sampler, refreshed on each `/health` request.
    ///
    /// Why (issue #35): `GET /health` reports `rss_mb` and `cpu_pct`. CPU
    /// usage is a delta between two `sysinfo` refreshes, so the sampler must
    /// persist between requests — hence the shared `Mutex`.
    /// What: a `tokio::sync::Mutex<SysMetrics>` so the async health handler
    /// can sample without blocking the runtime. `/health` is polled at ~2 s
    /// intervals so lock contention is negligible.
    /// Test: `health_includes_resource_fields`.
    pub sys_metrics: Arc<tokio::sync::Mutex<trusty_common::sys_metrics::SysMetrics>>,
    /// Embedder worker pool with priority lanes (issue #41 Phase 1).
    ///
    /// Why: Centralises every embedding call so interactive search queries
    /// never wait behind a long-running reindex. Wrapped in
    /// `Arc<RwLock<Option<…>>>` so the background embedder-init task can
    /// install the pool after `run_daemon` has already started serving
    /// requests — handlers observe the pool atomically via
    /// `embed_pool.read().await.clone()`.
    /// What: `None` until `install_embed_pool` is called; subsequent reads
    /// see a cloneable `Arc<EmbedPool>`.
    /// Test: covered indirectly — `start_brings_pool_online`.
    pub embed_pool: Arc<RwLock<Option<Arc<crate::service::embed_pool::EmbedPool>>>>,
    /// Prometheus recorder handle, populated by `start.rs` when the recorder
    /// is installed. `None` in tests / when the recorder is skipped.
    ///
    /// Why: `start` installs the recorder at startup; a state built without it
    /// (tests) carries `None`. #9535 removed the `/metrics` route.
    /// What: `Some(MetricsState)` holds the render handle (`PrometheusHandle`
    /// is Clone and lock-free); `None` means no recorder was wired.
    /// Test: `install_recorder_renders_a_recorded_counter`.
    pub metrics: Option<crate::service::metrics::MetricsState>,
    /// Current OS PID of the `trusty-embedderd` sidecar process (issue #282).
    ///
    /// Why: the daemon's own RSS (`rss_mb` on `/health`) excludes the sidecar,
    /// which owns the ONNX arena. Surfacing the sidecar's RSS separately gives
    /// operators the full memory picture. `0` means the sidecar is not running
    /// (in-process / HTTP remote / UDS mode, or sidecar has exited).
    ///
    /// What: an `Arc<AtomicU32>` the forwarder `install_embedderd_pid_slot()`
    /// starts keeps equal to the supervisor's slot: a lazy first spawn, a
    /// recycle and a respawn publish the new pid; a restart gap or an idle
    /// shutdown publishes 0 and forwarding continues (#9828). Initialised to
    /// 0 so reads before the sidecar spawns return `None` from
    /// `current_embedderd_pid()`.
    ///
    /// Test: `health_includes_embedderd_rss_field` in `server.rs#tests` verifies
    /// the field is present in the health response.
    pub embedderd_pid_slot: Arc<std::sync::atomic::AtomicU32>,
    /// Handle of the currently-running pid-slot forwarder task (issue #829).
    ///
    /// Why: `install_embedderd_pid_slot` spawns a background task that copies
    /// the sidecar PID from the supervisor's Arc to the AppState's slot every
    /// 500 ms. The last `AbortHandle` lives here so a re-install aborts the old
    /// task (#829) and `stop_embedderd_pid_forwarder` ends it at shutdown
    /// (#9828), bounding the live forwarder tasks to at most one.
    /// What: `Arc<tokio::sync::Mutex<Option<AbortHandle>>>` so multiple clones of
    /// `SearchAppState` (e.g. the flush clone in `run_daemon`) share the handle.
    /// `None` until the first `install_embedderd_pid_slot` call.
    /// Test: `pid_slot_forwarder_does_not_leak_tasks`, `pid_forwarder_stops_on_shutdown`.
    pub embedderd_pid_forwarder_handle: Arc<tokio::sync::Mutex<Option<tokio::task::AbortHandle>>>,
    /// In-process graceful-shutdown trigger (issue #829 — ungraceful admin_stop).
    ///
    /// Why: `POST /admin/stop` previously called `std::process::exit(0)` directly
    /// from a detached task, which bypasses Rust destructors, the redb flush in
    /// `flush_all_indexes_on_shutdown`, and axum's graceful-connection drain.
    /// Hard-exiting mid-write can corrupt the redb corpus (the B-tree file is not
    /// guaranteed to be in a consistent state if the write-half of a transaction
    /// is aborted by SIGKILL-equivalent). Using a `watch` channel lets
    /// `admin_stop_report` signal `run_daemon` (which holds the send half wrapped
    /// in `Arc`) to drop the axum server cleanly, flushing all data first.
    ///
    /// What: a `watch::Sender<bool>` whose receiver is polled by `run_daemon` as
    /// an additional shutdown trigger alongside the OS SIGTERM/SIGINT handler.
    /// When the value becomes `true`, the axum `with_graceful_shutdown` future
    /// resolves and the normal post-serve flush path runs.
    ///
    /// Test: `admin_stop_triggers_graceful_shutdown` in `state_tests.rs`.
    pub shutdown_tx: Arc<watch::Sender<bool>>,
    /// Cached result of the startup update check (issue #537).
    ///
    /// Why: `/health` should report `update_available` without hitting crates.io
    /// on every probe. A single background check at daemon startup stores the
    /// result here; the health handler reads it without a network call.
    /// What: `None` = up-to-date or check not yet done; `Some("x.y.z")` = newer
    /// version available. Populated by a `tokio::spawn` in `start.rs`.
    /// Test: indirectly by the `/health` endpoint tests in this module.
    pub update_available: Arc<std::sync::Mutex<Option<String>>>,
    /// Count of indexes from `indexes.toml` that failed to warm-boot on the
    /// current daemon start (issue #764).
    ///
    /// Why: operators need a machine-readable signal that some registered
    /// indexes did NOT load — without it, a TCC-denied or corrupt index is
    /// silently absent from search results and `/health`, with no visible
    /// error. Surfacing the count lets `/health` flag `warmboot_failed_indexes`
    /// and lets `trusty-search health` warn the operator.
    /// What: an `AtomicUsize` incremented by `start.rs` once per failed
    /// warm-boot restore; reset to 0 on each daemon start. `0` = all
    /// registered indexes loaded successfully.
    /// Test: `health_reports_warmboot_failures` in server tests.
    pub warmboot_failed_indexes: Arc<std::sync::atomic::AtomicUsize>,
    /// Warm-boot summary surfaced on `GET /health` (issue #873).
    ///
    /// Why: when `cargo install` changes the binary cdhash, macOS TCC revokes
    /// Full Disk Access and the daemon silently loads only ~2 indexes instead
    /// of ~102. Operators have no machine-readable way to detect this without
    /// tailing logs. `WarmBootSummary` gives `indexes_loaded`,
    /// `indexes_skipped_tcc`, `indexes_skipped_timeout`, and a
    /// `warm_boot_degraded` flag so monitoring or a simple `curl /health`
    /// shows the regression immediately.
    /// What: written once by `restore_indexes` in `start.rs` after warm-boot
    /// completes; read by the health handler. Protected by `Mutex` because
    /// `WarmBootSummary` contains non-atomic fields.
    /// Test: `health_surfaces_warmboot_summary` in server tests.
    pub warmboot_summary: Arc<std::sync::Mutex<WarmBootSummary>>,
    /// Count of indexes registered on the PREVIOUS successful daemon start,
    /// persisted to `daemon.env` (or a sibling file) so a fresh boot can
    /// compare its `indexes_loaded` against the prior-known count (issue #873).
    ///
    /// Why: `cargo install` silently drops FDA after changing the cdhash;
    /// without a prior-count baseline, the daemon has no way to know whether
    /// loading only 2 of 102 indexes is expected or a regression.
    /// What: an `AtomicUsize` loaded from `prior_index_count.txt` in
    /// `daemon_dir()` at startup by `start.rs`, written by the same module
    /// after warm-boot completes. `0` = no prior run known (first run).
    /// Test: `health_emits_fda_hint_when_loaded_below_prior_count`.
    pub prior_index_count: Arc<std::sync::atomic::AtomicUsize>,
    /// Cached RSS (MB) from the most recent successful `sys_metrics.sample()`.
    ///
    /// Why (issue #1016): when `sys_metrics.try_lock()` fails in the health
    /// handler (i.e. another health poll is concurrently sampling), returning 0
    /// causes monitors that alert on `rss_mb == 0` to false-alarm. Caching the
    /// last good sample and returning it on contention prevents false alarms.
    /// What: an `AtomicU64` written on every successful `SysMetrics::sample()`
    /// call; read by `health_report` as a fallback when `try_lock()` fails.
    /// `0` only on the very first health poll before any sample has ever landed.
    /// Test: `health_rss_fallback_on_contention` in state_tests.rs.
    pub last_rss_mb: Arc<std::sync::atomic::AtomicU64>,
    /// RSS (MB) observed immediately after the most recent memory-pressure
    /// reclaim sweep; `0` = no reclaim has happened in the current pressure
    /// episode (issue #2846 review — MEDIUM: reclaim/rehydrate thrash).
    ///
    /// Why: without hysteresis, steady-state RSS sitting at/above the
    /// high-water mark (e.g. a host whose genuine baseline usage is near the
    /// ceiling, independent of evictable caches) makes
    /// `run_memory_pressure_tick` force a full-fleet cache clear on EVERY
    /// tick (default every 30s) forever — each one forcing every query lane
    /// to re-rehydrate BM25/chunks/entities from redb, which is pure churn
    /// with no memory benefit once nothing new has accumulated to reclaim.
    /// This atomic is the hysteresis baseline: a sweep only runs when current
    /// RSS has risen past the RSS observed right after the previous sweep,
    /// meaning caches have measurably repopulated and there is something new
    /// to reclaim. Dropping back under the high-water mark resets it to `0`
    /// so the next pressure episode always reclaims on its first crossing.
    /// What: an `AtomicU64` written by `run_memory_pressure_tick`: reset to
    /// `0` whenever RSS is observed below the high-water mark, and set to the
    /// post-reclaim RSS after every sweep.
    /// Test: `tickers::memory_pressure_tests::hysteresis_skips_when_rss_has_not_risen`
    /// (pure decision) and `restart_branch_signals_shutdown_tx_when_still_over_hard_limit`
    /// (end-to-end orchestration) in `service/server/memory_pressure_tests.rs`.
    pub last_reclaim_rss_mb: Arc<std::sync::atomic::AtomicU64>,
    /// Cached CPU percentage (f32 bits) from the last successful sample.
    ///
    /// Why (issue #1016): same rationale as `last_rss_mb` — avoids returning
    /// `cpu_pct == 0.0` when the metrics lock is transiently contended.
    /// What: stores `f32::to_bits()` in an `AtomicU32`; `health_report` reads
    /// it via `f32::from_bits()` on contention.
    /// Test: `health_rss_fallback_on_contention` in state_tests.rs.
    pub last_cpu_pct_bits: Arc<std::sync::atomic::AtomicU32>,
    /// In-memory cache of the last Unix timestamp written to `last_queried_unix`
    /// for each index (PR #1103 — eliminate sync disk read on query hot path).
    ///
    /// Why: the search handler calls `persistence::read_last_queried_unix` on
    /// every query to enforce the 60-second write rate-limit. That function opens
    /// and parses `indexes.toml` synchronously inside an async handler, adding
    /// O(disk I/O) to every warm query. This map is the in-memory substitute: the
    /// hot path reads from here (no disk I/O); the background write task updates
    /// both this map and `indexes.toml` after a successful write.
    /// What: `DashMap<IndexId, u64>` keyed by index id; value is the last Unix
    /// second that was successfully written. `None` (absent key) means the write
    /// interval has elapsed or the field was never written.
    /// Test: `last_queried_cache_rate_limits_disk_writes` in `tests_search.rs`.
    pub last_queried_write_cache: Arc<DashMap<crate::core::registry::IndexId, u64>>,
    /// Embedder functional-health tracker (issue #1003).
    ///
    /// Why: the sidecar process can be alive (so `is_embedder_ready()` returns
    /// `true`) but stalled — returning zero embed results for tens of minutes
    /// during an ANE/CoreML session freeze. Without this tracker `/health`
    /// silently reports `"embedder":"ready"` while BM25-only fallback is in
    /// effect. `EmbedderStallTracker` records success/timeout events from the
    /// actual embed call path so `/health` can surface `"stalled"` with
    /// `embedder_last_ok_secs_ago` and `embedder_recent_timeout_count`.
    ///
    /// What: an `Arc<EmbedderStallTracker>` written by `EmbedPool::embed()` and
    /// read by `health_report`. The Arc is cloned into the embed pool on
    /// construction via `install_embed_pool`.
    /// Test: `health_reports_stalled_embedder` in tests_health.rs.
    pub embedder_stall_tracker: Arc<crate::service::stall_tracker::EmbedderStallTracker>,
    /// Live filesystem watchers, one per registered index (issue #1621).
    ///
    /// Why: epic #1619 WI-2 activates the dormant `FileWatcher` so a file save
    /// triggers incremental indexing within the 500ms debounce window. The
    /// daemon owns watcher lifetimes here so they start on index registration
    /// (warm-boot + `POST /indexes`), stop on `DELETE /indexes/:id`, and are all
    /// torn down on graceful shutdown (SIGTERM). Because watchers are keyed off
    /// registered handles — which only exist for allowlisted repos — this is a
    /// no-op for unregistered repos by construction.
    /// What: a cheap-to-clone `WatcherManager` (Arc inside) shared across every
    /// handler clone of the state.
    /// Test: `crate::service::watcher_manager::tests` cover the manager;
    /// `save_triggers_incremental_index_via_manager` covers the live path.
    pub watcher_manager: crate::service::watcher_manager::WatcherManager,
    /// Boot-time reconcile summary surfaced on `GET /health` (issue #1672).
    ///
    /// Why: boot-reconcile logs at `info!` but previously exposed nothing on
    /// `/health`. Operators debugging stale search results had to tail daemon
    /// logs; making the summary machine-readable lets monitoring scripts and
    /// `trusty-search health` detect reconciliation failures instantly.
    /// What: written by `reconcile_stale_indexes` as it runs (in-progress) and
    /// when it completes. Protected by `Mutex` because `ReconcileSummary` has
    /// non-atomic fields. Defaults to a zeroed/incomplete summary before the first
    /// reconcile run. Read by `health_report` on every `/health` poll.
    /// Test: `health_includes_reconcile_summary` in tests_health.rs verifies the
    /// field appears in the JSON response after reconcile runs.
    pub reconcile_summary: Arc<std::sync::Mutex<ReconcileSummary>>,
    /// Test-only override for the persisted `indexes.toml` path (issue #2717).
    ///
    /// Why: `GET /indexes` handlers resolve `PersistedIndex::repo_identity`
    /// through `persistence::load_index_registry()`, which reads the process-wide
    /// `TRUSTY_DATA_DIR` env var via `getenv` at request time. `set_var` /
    /// `remove_var` are NOT thread-safe (they realloc the C `environ` array), so a
    /// concurrent env-mutating test — even one touching an unrelated variable —
    /// racing this `getenv` produces a torn read: `data_dir()` then falls back to
    /// the real system data dir, the seeded registry is not found, and the
    /// `?repo_identity=` filter assertions fail intermittently under parallel
    /// load. This is the injection seam (mirroring the existing
    /// `load_index_registry_at` / `save_index_registry_at` path-injectable
    /// variants) that lets tests point the handler at an explicit `indexes.toml`
    /// and never touch global env — matching the #2702 / #2715 precedent of
    /// removing shared env state from the tested path rather than serialising
    /// around it.
    /// What: `None` in production ⇒ handlers read the env-resolved
    /// `load_index_registry()`. `Some(path)` ⇒ they read that file directly via
    /// `load_index_registry_at`, bypassing `TRUSTY_DATA_DIR` entirely. Set only by
    /// [`SearchAppState::with_registry_path`].
    /// Test: `list_indexes_repo_identity_tree_filter` and
    /// `list_indexes_repo_identity_details_and_filter` construct state with this
    /// override and assert with zero env mutation.
    pub registry_path_override: Option<std::path::PathBuf>,
    /// Which files the #767 opt-in index allowlist is read from.
    ///
    /// Why: the allowlist gate refuses any root it does not recognise, so a
    /// test that registers an index has to be able to say which roots are
    /// approved WITHOUT writing the developer's real
    /// `~/.config/trusty-search/allowlist.toml` or their `tm` project registry.
    /// Injecting through state follows the `registry_path_override` precedent
    /// (#2717) and keeps the gate free of process-global state.
    /// What: `AllowlistPaths::default()` in production ⇒ the real XDG allowlist
    /// and the real project registry. Tests point both at fixtures via
    /// [`SearchAppState::with_allowlist_paths`].
    /// Test: every test in `tests_allowlist_gate_767.rs`.
    pub allowlist_paths: crate::allowlist::AllowlistPaths,
    /// Concrete handle to the currently-installed
    /// [`SwitchableEmbedder`](crate::service::embedder_supervisor::SwitchableEmbedder)
    /// (epic #3524 slice 6 — PR 1/5).
    ///
    /// Why: `embedder_slot` only holds the trait-object view
    /// (`Arc<dyn Embedder>`), which is enough for every existing call site
    /// (search, reindex, the embed pool). A future hot-swap orchestrator
    /// (PR-3) and `/health` (PR-2) need the CONCRETE `SwitchableEmbedder` so
    /// they can call `swap_to`/`active()` — those methods aren't on the
    /// `Embedder` trait, so a trait object alone can't reach them without an
    /// `Any`-downcast. Stashing the concrete `Arc` here avoids that.
    /// What: `None` until `install_switchable_embedder` runs (mirrors the
    /// `embedder_slot` deferred-init timing — see the ordering note on
    /// `install_switchable_embedder` for the one-instant gap between the two).
    /// Backed by [`ArcSwapOption`] rather than a `tokio::sync::RwLock`
    /// (epic #3524 slice 6 — PR 2/5, issue #1006's non-blocking-`/health`
    /// precedent): `/health` reads this on every 2 s external probe poll and
    /// must never park on a lock — `ArcSwapOption::load_full` is wait-free
    /// with respect to a concurrent `store`, so there is no `try_read()`
    /// contention-fallback branch to reason about here at all.
    /// Test: `switchable_embedder_installed_alongside_embedder` in
    /// `state_tests.rs`.
    pub switchable_embedder:
        Arc<ArcSwapOption<crate::service::embedder_supervisor::SwitchableEmbedder>>,
    /// Last deferred-embed catch-up completion epoch this handler observed
    /// (issue #3748 slice A).
    ///
    /// Why: `crate::service::reindex::deferred_embed_completion_epoch()` is a
    /// process-global counter bumped every time the size-ordered catch-up
    /// queue fully drains. `health_report` compares the current epoch
    /// against this per-instance value on every poll; a mismatch means at
    /// least one drain happened since the last poll, so it re-derives
    /// `warmboot_summary.warm_boot_degraded` instead of leaving it sticky
    /// until a restart. Per-instance (not another global) so parallel tests
    /// constructing their own `SearchAppState` never cross-contaminate each
    /// other's "have I already handled this epoch" bookkeeping.
    /// What: `AtomicU64`, `0` until the first drain is observed.
    /// Test: `recompute_warm_boot_degraded` tests in `tests_health_degraded.rs`
    /// call it directly (bypassing the epoch gate) to keep those tests
    /// hermetic and unaffected by unrelated catch-up activity elsewhere in
    /// the test binary.
    pub last_seen_defer_embed_epoch: Arc<std::sync::atomic::AtomicU64>,
    /// The warm-all job and the residency pins it grants (#9027). Shared by
    /// `POST /warm`, `GET /warm/status`, their socket twins, and the
    /// idle-eviction and residency tickers that honour the pins.
    pub warm: Arc<super::warm_all::WarmTracker>,
    /// #10533: tm's last pulled active-project set. Written by the residency
    /// pull ticker, read by the residency sweep to pin members and park
    /// non-members after the grace period.
    pub residency_pins: Arc<super::residency_pins::ResidencyPins>,
    /// #14094 C1: per-index real-query clock and in-flight query count, read
    /// by the query-idle eviction.
    pub query_activity: Arc<super::query_activity::QueryActivity>,
    /// #14094 C2: the resident-index byte budget ledger, read by cold-load
    /// admission and the idle/budget sweep.
    pub resident_budget: Arc<super::resident_budget::ResidentBudget>,
}

/// Per-boot summary of warm-boot index loading, surfaced on `GET /health`.
///
/// Why (issue #873): `cargo install` changes the binary cdhash and silently
/// revokes macOS TCC Full Disk Access, causing the daemon to load only 2 of
/// ~102 indexes. Making this visible on `/health` turns a silent degradation
/// into a loud, machine-readable signal.
/// Why (issue #1091): scan timeouts silently produce 0-chunk indexes
/// indistinguishable from healthy empty indexes; adding `indexes_skipped_timeout`
/// to the `warm_boot_degraded` gate makes this a distinct, machine-readable
/// signal on `/health` so monitors and `trusty-search health` can alert without
/// tailing logs.
/// What: counts of loaded and skipped indexes split by skip reason; a boolean
/// `warm_boot_degraded` flag set when at least one TCC-skip or scan-timeout
/// happened, or when loaded < 80% of prior known count.
/// Test: `health_surfaces_warmboot_summary` in server tests;
///       `warmboot_summary_timeout_sets_degraded_flag` unit test in
///       `commands/prior_index_count.rs`.
#[derive(Clone, Default, serde::Serialize)]
pub struct WarmBootSummary {
    /// Number of indexes successfully loaded during warm-boot.
    pub indexes_loaded: usize,
    /// Number of indexes skipped because their volume was TCC-denied
    /// (PermissionDenied error or probe timeout on an external volume).
    /// #12365: `/health` reports the LIVE count of entries, and `roots.toml`
    /// roots, still held back by a probe stall. One that loads leaves the
    /// count. One whose root answers its re-probe but then fails to restore
    /// (a TCC denial) is marked failed: its signal moves from this field and
    /// `warm_boot_degraded` to `indexes_failed`, which does not set
    /// `warm_boot_degraded`.
    pub indexes_skipped_tcc: usize,
    /// How many of `indexes_skipped_tcc` have a root on an external volume.
    ///
    /// Why (#12587): `indexes_skipped_tcc` also counts probe stalls on the
    /// boot volume and on Linux, where Full Disk Access is never the cause.
    /// Consumers name Full Disk Access only when this is non-zero.
    /// What: `/health` reads it live from
    /// `ColdIndexStore::probe_skipped_external_len`, the same way as
    /// `indexes_skipped_tcc`. It does not set `warm_boot_degraded` on its own.
    /// Test: `health_counts_only_external_probe_skips_as_external`.
    #[serde(default)]
    pub indexes_skipped_external: usize,
    /// Number of indexes skipped due to scan timeout (not TCC — slow or
    /// network-backed filesystem). Issue #1091: these are counted in
    /// `warm_boot_degraded` so monitors can detect scan-timeout degradation
    /// without tailing logs, distinguishing it from a healthy empty index.
    pub indexes_skipped_timeout: usize,
    /// Number of registered indexes warm-boot excluded because the #767
    /// allowlist union does not approve their root (or the hard denylist
    /// refuses it).
    ///
    /// Why (#5926): these indexes stay in `indexes.toml` and simply never enter
    /// the in-memory registry, so every other counter here reads clean. A boot
    /// that dropped 103 of 121 registered indexes reported `indexes_skipped_tcc:
    /// 0` alongside a "< 80% of prior" error whose remedy text was re-granting
    /// Full Disk Access — the one explanation the counters ruled out. This
    /// counter is the machine-readable form of the cause, and a monitor can tell
    /// an allowlist decision from a permissions failure without reading logs.
    /// What: counted by `retain_approved_entries`; any non-zero value forces
    /// `warm_boot_degraded`. An index kept because the allowlist was UNREADABLE
    /// is not counted — nothing was excluded there.
    /// Test: `warmboot_summary_unapproved_sets_degraded_flag` in
    /// `commands/prior_index_count.rs`;
    /// `warmboot_counts_every_entry_the_allowlist_excluded` in
    /// `commands/start/restore.rs`.
    pub indexes_skipped_unapproved: usize,
    /// `true` when any of the following hold:
    /// - `indexes_skipped_tcc > 0` (TCC / FDA denial)
    /// - `indexes_skipped_timeout > 0` (scan timeout — issue #1091)
    /// - `indexes_skipped_unapproved > 0` (the allowlist gate excluded a
    ///   registered index — #5926)
    /// - `indexes_stage_failed > 0` (a registered index has a failed search
    ///   lane — issue #1870; renamed from `indexes_corpus_failed` by #5927)
    /// - `indexes_corpus_failed > 0` (a registered index's durable corpus
    ///   failed to open — issue #5927; a strict subset of the line above,
    ///   OR'd in so a corpus failure recorded outside warm-boot stage
    ///   derivation still degrades the daemon)
    /// - `indexes_loaded` is less than 80% of the prior-known count
    ///   (suggesting a large fraction of indexes are missing, e.g. after
    ///   FDA was revoked)
    ///
    /// External monitors should poll this boolean as the single machine-readable
    /// warm-boot health signal; the individual counters carry the root cause.
    pub warm_boot_degraded: bool,
    /// Number of indexes registered but deferred to lazy-load (issue #993).
    ///
    /// Why: when `TRUSTY_WARMBOOT_MAX_INDEXES` caps the eager warm-boot, the
    /// remaining indexes are parked in the cold store. This counter shows how
    /// many are still waiting for their first query to trigger an on-demand load.
    /// It decreases as indexes are lazily loaded during the daemon's lifetime.
    /// `0` when `TRUSTY_WARMBOOT_MAX_INDEXES` is unset (all indexes eagerly loaded).
    /// What: reported on every `GET /health` response; read from `ColdIndexStore::len`.
    /// Test: `health_surfaces_warmboot_summary` in server tests.
    pub indexes_lazy: usize,
    /// Number of cold indexes that permanently failed to restore (issue #1106).
    ///
    /// Why: before #1106, a cold index whose `restore_fn` returned `false`
    /// (blocked volume, missing root_path) stayed in `entries` forever, so
    /// `indexes_lazy` never decreased and every query re-entered the expensive
    /// restore path. After the fix, such entries are moved to `failed_entries`
    /// and this counter reflects the distinct "permanently failed" state so
    /// operators can see at a glance that some indexes need intervention (daemon
    /// restart or re-registration) rather than assuming they are merely pending.
    /// What: reported on every `GET /health` response; read from
    /// `ColdIndexStore::failed_len`. `0` is the normal steady-state value.
    /// Test: `health_failed_index_reported` in server tests.
    pub indexes_failed: usize,
    /// Number of registered indexes whose durable redb corpus failed to open
    /// (issues #1870, #5927).
    ///
    /// Why: distinct from every other counter here. `indexes_failed` and
    /// `warmboot_failed_indexes` count entries that never made it into the
    /// registry (cold-store restore failure / TCC denial). An index hit by
    /// #1870, by contrast, DOES register — it warm-boots with a healthy-looking
    /// `chunk_count` but a `DatabaseAlreadyOpen` / incompatible-format corpus
    /// open failure marks all its stages `Failed` (see the `corpus_open_failed`
    /// guard in `derive_warm_boot_stages`), so free-text / BM25 / hybrid queries
    /// silently return `[]` while `/health` previously reported `"ok"`.
    ///
    /// #5927 narrowed this counter to the fact its name states. It used to key
    /// off `IndexStages::any_failed()`, so a failed SEMANTIC lane on an index
    /// whose corpus opened fine incremented it too — and two investigations
    /// read the name literally, checked every index's `corpus_open_failure`
    /// (correctly `null`), found nothing, and dismissed a live count of `1` as
    /// a stale snapshot. The any-lane count now lives under its own name,
    /// [`Self::indexes_stage_failed`], which is a strict superset of this one:
    /// a corpus-open failure fails every lane.
    /// What: computed live on every `GET /health` poll from
    /// `CodeIndexer::corpus_open_failed` — the same flag
    /// `GET /indexes/:id/status` reports as `corpus_open_failure`, so the two
    /// surfaces can no longer disagree. Not persisted; `0` is the healthy
    /// steady state. A contended `indexer` lock undercounts this poll only
    /// (`indexes_stage_failed` reads a different lock and still fires).
    /// Test: `health_counts_a_corpus_open_failure_under_both_names`,
    /// `health_does_not_count_a_semantic_lane_failure_as_a_corpus_failure`,
    /// `health_stays_degraded_when_the_corpus_flag_read_is_contended` in
    /// `stage_failed_5927_tests`; `health_reports_degraded_when_corpus_open_failed`
    /// in `tests_health_degraded`.
    #[serde(default)]
    pub indexes_corpus_failed: usize,
    /// Number of registered indexes with at least one `Failed` search lane —
    /// lexical, semantic, or graph (issue #5927).
    ///
    /// Why: this is what `indexes_corpus_failed` actually measured before
    /// #5927, under a name that promised something narrower. The count was
    /// always right; only the name was wrong. Keeping it — under an accurate
    /// name — is what stops the split from creating a blind spot: an index
    /// whose embed lane died still serves no vector results, and that is worth
    /// degrading the daemon over whether or not its corpus opened.
    /// What: computed live in the same `GET /health` registry scan, from
    /// `IndexStages::any_failed()`. Non-zero forces `warm_boot_degraded = true`
    /// and the top-level `status` to `"degraded"`, exactly as the old
    /// `indexes_corpus_failed` did — so no daemon that used to report
    /// `"degraded"` stops doing so. A contended `stages` lock fails open for
    /// that poll and is counted in [`Self::indexes_health_scan_skipped`].
    /// Test: `health_does_not_count_a_semantic_lane_failure_as_a_corpus_failure`
    /// and `health_counts_a_corpus_open_failure_under_both_names` in
    /// `stage_failed_5927_tests`.
    #[serde(default)]
    pub indexes_stage_failed: usize,
    /// Number of registered handles whose `stages` lock was contended (a
    /// `try_read()` miss) during the most recent `/health` scan for
    /// `indexes_stage_failed` (issue #1870 review follow-up).
    ///
    /// Why: the health handler must never block on a contended lock (issue
    /// #1006), so a miss fails open (treated as "not failed" for that poll).
    /// That is the correct trade-off, but it means a *persistently* contended
    /// handle could in principle stay invisibly excluded from
    /// `indexes_stage_failed` forever. This counter makes that failure mode
    /// observable: `0` on every healthy poll; a handle stuck under sustained
    /// write-lock contention shows up as a repeated non-zero count here (and
    /// by index id at `debug!` in the daemon log) across consecutive polls,
    /// which is the signal an operator needs to notice a persistent miss
    /// rather than a one-off scheduling blip.
    /// What: computed live on every `GET /health` poll in `health_report`;
    /// not persisted. Does not change the underlying fail-open behavior.
    /// Test: `health_stays_ok_when_no_corpus_failed` in `tests_health_degraded`
    /// covers the steady-state `0` case.
    #[serde(default)]
    pub indexes_health_scan_skipped: usize,
}

/// Per-boot reconcile summary surfaced on `GET /health` (issue #1672).
///
/// Why: boot-time reconciliation catches stale indexes but previously only
/// logged results. This struct makes the outcome machine-readable on `/health`
/// so operators can see at a glance whether reconciliation finished, how many
/// files were caught up, and whether any index failed — without tailing logs.
/// What: written incrementally by `reconcile_stale_indexes` as each index is
/// processed. `in_progress` is `true` from start until all background tasks
/// have signalled completion. `degraded` becomes `true` if any index
/// encountered an error during reconciliation.
/// Test: `health_includes_reconcile_summary` in server/tests_health.rs.
#[derive(Clone, Default, serde::Serialize)]
pub struct ReconcileSummary {
    /// `true` while `reconcile_stale_indexes` is still running background tasks.
    /// Flips to `false` once all per-index tasks have completed or been skipped.
    pub in_progress: bool,
    /// Count of indexes that were already up-to-date (no changes needed).
    pub up_to_date: usize,
    /// Count of indexes reconciled via per-file delta (git or mtime path).
    pub delta_reindexed: usize,
    /// Count of indexes that fell back to a full reindex
    /// (delta too large, git unavailable, etc.).
    pub fell_back_to_full: usize,
    /// Count of indexes skipped because no baseline timestamp was available
    /// (never indexed, or non-git with no persisted `last_indexed_unix`).
    pub skipped_no_data: usize,
    /// Total number of individual files queued for reindex across all delta
    /// reconciles. Does not count full-reindex files (those are unbounded).
    pub files_reconciled: usize,
    /// `true` when at least one index encountered an error during reconciliation
    /// (the error was logged; the index may still be partially usable).
    pub degraded: bool,
    /// Issue #4680: count of indexes that were re-driven because they had never
    /// been walked in this daemon's lifetime while still owing lexical work —
    /// the "stuck at `chunk_count = 0`" case that both staleness markers
    /// classify as needing nothing.
    ///
    /// Why: these indexes previously landed in `up_to_date` (git path) or
    /// `skipped_no_data` (mtime path), which made a total indexing outage read
    /// as a clean reconcile. Counting them separately is what lets an operator
    /// tell "nothing needed doing" from "221 indexes had no data at all".
    /// What: incremented by `reconcile_one_index` immediately before it spawns
    /// the recovery reindex.
    /// Test: `stuck_unwalked_git_index_is_retried_not_marked_up_to_date` and
    /// `stuck_unwalked_non_git_index_is_retried_not_skipped` in
    /// `service/reconcile_tests.rs`.
    pub stuck_retried: usize,
    /// Issue #4733: count of indexes left untouched because git could not be
    /// asked whether the mtime catch-up walk would be safe.
    ///
    /// Why: that walk honours `SKIP_DIRS` but NOT `.gitignore`, so it may only
    /// run on a root with a corroborated absence of any repository. When the
    /// probe says otherwise — a work tree with no HEAD to compare against
    /// (unborn HEAD), or a repository git declined to read — reconcile has no
    /// safe, cheap signal and does nothing. This is a distinct fact from
    /// `skipped_no_data`, which means "there is a baseline mechanism, it just
    /// has no data yet"; folding the two would report a security refusal as
    /// ordinary emptiness and hide it from the operator.
    /// What: incremented by `reconcile_one_index` on the refuse branch. These
    /// indexes still serve (with `results_may_be_stale`), the live watcher
    /// still tracks them, and the #4680 never-walked guard still re-drives them.
    /// Test: `broken_git_repo_refuses_rather_than_mtime_walking` and
    /// `unborn_head_repo_is_refused_once_not_reindexed_every_boot` in
    /// `service/reconcile_tests.rs`.
    pub skipped_unresolvable_git: usize,
}
