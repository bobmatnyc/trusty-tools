use crate::core::indexer::CodeIndexer;
use dashmap::DashMap;
use std::sync::Arc;
use tokio::sync::RwLock;

/// Staged-pipeline lifecycle status of a single indexing stage (issue #109,
/// Phase 1).
///
/// Why: the staged pipeline splits a reindex into three logical stages
/// (lexical → semantic → graph). Callers need to see per-stage progress so a
/// search can opt into the lanes that are ready without blocking on the
/// embedder. A coarse-grained `Pending | InProgress | Ready | Skipped` keeps
/// the wire payload tiny and is enough to drive graceful degradation in the
/// search handler.
/// What: a four-variant enum serialised in snake_case (`pending`,
/// `in_progress`, `ready`, `skipped`) so the JSON wire format matches the
/// ticket spec exactly.
/// Test: `service::reindex::tests::stage_states_advance_through_pipeline`
/// (Phase 1) and the e2e tests under `core::registry::tests`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StageStatus {
    /// Stage has not started yet (default on registry).
    #[default]
    Pending,
    /// Stage is currently running.
    InProgress,
    /// Stage completed successfully.
    Ready,
    /// Stage was deliberately skipped (e.g. `--lexical-only` opts out of
    /// stages 2 and 3 permanently). Distinct from `Pending`/`Ready` so
    /// callers can tell "never going to happen" from "not started yet".
    Skipped,
    /// Issue #601: the stage failed and its results are NOT queryable. Used by
    /// the reindex non-empty gate when a full-pipeline index walked files but
    /// the embedder produced zero vectors (silent embed failure). Distinct from
    /// `Skipped` (deliberate opt-out) and `Pending` (not started) so callers —
    /// and `/health` / `GET /indexes/:id` — can surface a LOUD failure instead
    /// of a false-green ready state.
    Failed,
}

impl StageStatus {
    /// True when this stage's results are queryable.
    pub fn is_ready(self) -> bool {
        matches!(self, StageStatus::Ready)
    }
}

/// Live per-stage state surfaced on `IndexHandle::stages`.
///
/// Why: the staged-pipeline status surface (issue #109) needs a place to
/// store per-stage timing + counters that the search handler can consult to
/// decide which lanes are available. Wrapped in `Arc<RwLock<>>` on the
/// handle so reindex tasks can flip the state without rebuilding the entry.
/// What: a tiny struct carrying the status plus optional started/completed
/// RFC-3339 timestamps and stage-specific counters. All fields are optional
/// so callers can read partial progress mid-reindex.
/// Test: covered by the staged-pipeline e2e tests in `service::reindex`.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct StageState {
    pub status: StageStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<String>,
    /// Files processed (lexical stage). `None` when the field is not
    /// applicable to this stage.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files: Option<usize>,
    /// Chunks committed to the lexical stage. Surfaced as `chunks` in the
    /// JSON payload.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chunks: Option<usize>,
    /// Embedded chunks — a running counter for the CURRENT pass, not
    /// cumulative coverage (issue #4787).
    ///
    /// Why: this counts what THIS boot's / this reindex's embed pass computed.
    /// When a persisted HNSW snapshot is already current, nothing needs
    /// embedding and the field reads `0` on an index whose semantic search is
    /// fully functional — the exact signature of a dead vector lane (#2178), so
    /// an operator triaging a suspected semantic failure draws the wrong
    /// conclusion from it. The name is kept for wire compatibility;
    /// `GET /indexes/:id/status` carries the cumulative truth beside it as
    /// `semantic_coverage.vectors_present`, read from the live vector store.
    /// Test: `status_semantic_coverage_reports_live_vector_count`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub embedded: Option<usize>,
    /// Total chunks to embed (semantic stage denominator).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total: Option<usize>,
    /// Issue #601: human-readable failure reason when `status == Failed`.
    /// `None` for every other state. Surfaced on `GET /indexes/:id` so an
    /// operator sees WHY a stage failed without reading daemon logs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    /// #8884: chunks the last embed pass could not give a vector because the
    /// store refused their embedding as NaN or all-zero (#764).
    ///
    /// Why: the embedder returns the same bad vector on every pass, so these
    /// chunks can never be closed. Counting them as a gap would hold the stage
    /// `failed`, and a failed stage takes the whole index lexical-only.
    /// What: set on a `ready` semantic stage; `ready` then means every other
    /// corpus chunk has a vector. `None` when the pass refused none.
    /// Test: `a_rejected_embedding_is_reported_and_does_not_fail_the_stage`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vectors_rejected: Option<usize>,
    /// #6524: the stage is parked on an operator pause rather than working.
    ///
    /// Why: a paused embedding stage is legitimately `InProgress` — it owes
    /// work and will finish it — so `status` alone cannot tell an operator
    /// "stopped on purpose" from "running". This is the field that does. No new
    /// `StageStatus` variant was added for it: the five existing variants are
    /// what every consumer already branches on, and a sixth would change the
    /// `status` string under consumers that never asked about pausing.
    /// What: only `stages.semantic` is ever `true` — embedding is the only
    /// pausable stage (owner ruling, #6524) — and only for as long as the
    /// pause is held. It is projected from `IndexHandle::embedding_pause` at
    /// status-read time rather than written here, so the flag has one owner.
    /// Test: `status_reports_the_semantic_stage_as_paused` in
    /// `service::server::embedding_pause_tests`.
    pub paused: bool,
}

impl StageState {
    /// Build a fresh `Pending` stage.
    pub fn pending() -> Self {
        Self::default()
    }

    /// Build a stage that is permanently `Skipped` (used by `lexical_only`).
    pub fn skipped() -> Self {
        Self {
            status: StageStatus::Skipped,
            ..Self::default()
        }
    }

    /// Build a `Failed` stage carrying `reason` (issue #601). The
    /// `completed_at` timestamp records when the failure was detected.
    pub fn failed(reason: impl Into<String>) -> Self {
        Self {
            status: StageStatus::Failed,
            failure: Some(reason.into()),
            ..Self::default()
        }
    }
}

/// Per-index staged-pipeline snapshot. Three stages, in dependency order:
/// `lexical` → `semantic` → `graph`. The search handler reads this to derive
/// `search_capabilities` and gate lane participation.
///
/// Why: the v0.9.0 staged-pipeline refactor (issue #109) decouples the
/// synchronous lexical lane from the heavier embedder + graph stages. A
/// single struct holding all three states is cheaper to read than three
/// separate `Arc<RwLock<>>`s and keeps the JSON status payload coherent.
/// What: three `StageState` fields, serialised in the order the ticket spec
/// expects.
/// Test: `stage_status_capabilities_*` in this module.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct IndexStages {
    pub lexical: StageState,
    pub semantic: StageState,
    pub graph: StageState,
}

impl IndexStages {
    /// Compute the public `search_capabilities` array from the per-stage
    /// statuses. Mirrors the wire schema documented on the ticket:
    /// `["bm25", "literal", "exact_match"]` whenever lexical is ready,
    /// `+ ["vector"]` once semantic is ready, `+ ["kg"]` once graph is
    /// ready. Returned in deterministic order so caller diffs stay stable.
    pub fn search_capabilities(&self) -> Vec<&'static str> {
        let mut out = Vec::with_capacity(5);
        if self.lexical.status.is_ready() {
            out.push("bm25");
            out.push("literal");
            out.push("exact_match");
        }
        if self.semantic.status.is_ready() {
            out.push("vector");
        }
        if self.graph.status.is_ready() {
            out.push("kg");
        }
        out
    }

    /// Whether any of the three stages is `StageStatus::Failed`.
    ///
    /// Why (issue #1870): `/health` must detect a registered index whose
    /// durable corpus (or any lane) failed to open and report degraded instead
    /// of a blanket `"ok"`. Such an index warm-boots into the registry with a
    /// healthy-looking `chunk_count` but all stages marked `Failed` (see
    /// `derive_warm_boot_stages`' `corpus_open_failed` guard), so free-text /
    /// BM25 / hybrid queries silently return `[]`. This is the single predicate
    /// the health handler scans every handle with; it shares the exact
    /// Failed-dominates rule `lifecycle_status` uses so the two never diverge.
    /// What: `true` when lexical, semantic, or graph is `Failed`.
    /// Test: `any_failed_*` in this module + the health-handler regression
    /// `health_reports_degraded_when_corpus_open_failed` in
    /// `tests_health_degraded`.
    pub fn any_failed(&self) -> bool {
        self.lexical.status == StageStatus::Failed
            || self.semantic.status == StageStatus::Failed
            || self.graph.status == StageStatus::Failed
    }

    /// Compute the coarse top-level lifecycle status string used by the
    /// status endpoint's `status` field. Maps to:
    /// `created` → `walking` → `indexed_lexical` → `indexed_vector` → `ready`
    /// (or `ready` directly when stages 2 and 3 are `Skipped`).
    pub fn lifecycle_status(&self) -> &'static str {
        // Issue #601: ANY failed stage dominates the lifecycle status — a
        // zero-vector embed failure must report `failed`, never `ready`, so
        // `/health` and `GET /indexes/:id` surface the dead lane loudly.
        if self.any_failed() {
            return "failed";
        }
        match (self.lexical.status, self.semantic.status, self.graph.status) {
            (StageStatus::Pending, _, _) => "created",
            (StageStatus::InProgress, _, _) => "walking",
            // Lexical ready — categorise by semantic + graph
            (StageStatus::Ready, StageStatus::Skipped, _) => "ready",
            (StageStatus::Ready, StageStatus::Pending, _)
            | (StageStatus::Ready, StageStatus::InProgress, _) => "indexed_lexical",
            (StageStatus::Ready, StageStatus::Ready, StageStatus::Pending)
            | (StageStatus::Ready, StageStatus::Ready, StageStatus::InProgress) => "indexed_vector",
            (StageStatus::Ready, StageStatus::Ready, StageStatus::Ready) => "ready",
            (StageStatus::Ready, StageStatus::Ready, StageStatus::Skipped) => "ready",
            // Skipped lexical is not a state Phase 1 produces, but keep a
            // sensible default so a future opt-in does not crash callers.
            (StageStatus::Skipped, _, _) => "ready",
            // Any `Failed` stage is handled by the early-return guard above, so
            // this is unreachable in practice; the wildcard keeps the match
            // exhaustive and reports `failed` defensively for any residual case.
            _ => "failed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct IndexId(pub String);

impl IndexId {
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }
}

impl std::fmt::Display for IndexId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

pub struct IndexHandle {
    pub id: IndexId,
    pub indexer: Arc<RwLock<CodeIndexer>>,
    pub root_path: std::path::PathBuf,

    /// #7434: additional index roots this index also covers, beyond
    /// [`Self::root_path`]. Empty for every single-root index.
    ///
    /// Why: one index can span an OKG tree plus one tree per project (#7429).
    /// What: absolute, canonical directories, append-only — slot `n` is the
    /// `@root<n+1>/` prefix of every stored path under it
    /// ([`crate::core::index_roots`]). `root_path` stays the identity anchor:
    /// id derivation, storage placement and the #402/#2178 hijack gate read it
    /// alone.
    /// Test: `walk_covers_every_index_root` in `service::reindex::multi_root_tests`.
    pub additional_roots: Vec<std::path::PathBuf>,

    /// Subtrees (absolute paths) to restrict indexing to. Empty = walk the
    /// entire `root_path`. Sourced from `trusty-search.yaml`'s `paths:` field.
    ///
    /// Why: large polyrepos need to split a single tree into multiple logical
    /// indexes (e.g. `api/` vs `ui/`). Storing the absolute subtree set on the
    /// handle lets the reindex walker prune entire directories without
    /// per-file path arithmetic.
    pub include_paths: Vec<std::path::PathBuf>,

    /// Glob patterns to exclude (on top of the built-in `SKIP_DIRS` /
    /// `should_skip_path` checks). Each pattern is run through
    /// `repo_config::path_matches_any_glob`.
    pub exclude_globs: Vec<String>,

    /// File extension allow-list (without leading dot, e.g. `["rs", "py"]`).
    /// Empty = all supported extensions are indexed.
    pub extensions: Vec<String>,

    /// #12936: extensions admitted beyond the walker's `SOURCE_EXTS` (without
    /// leading dot, e.g. `["sql"]`). Empty = none. `extensions` still narrows.
    pub extra_extensions: Vec<String>,

    /// Domain-specific vocabulary fed to `QueryClassifier::classify_with_domain`
    /// at search time. Empty = standard classifier behaviour.
    pub domain_terms: Vec<String>,

    /// Issue #77 / #118: index prose docs (`*.md`, `CHANGELOG*`, ...).
    /// Default `true` as of v0.8.3 — the per-mode `is_allowed_for_mode`
    /// filter keeps these chunks out of `mode=code` results, and
    /// `mode=text` needs them indexed at all. Set via `include_docs:
    /// false` in `trusty-search.yaml` to opt out.
    pub include_docs: bool,

    /// Issue #100: honour `.gitignore` (plus `.ignore`, `.rgignore`,
    /// `.git/info/exclude`, global gitignore) during the reindex walk.
    /// Default `true`. Set to `false` via `trusty-search.yaml`'s
    /// `respect_gitignore: false` or the `POST /indexes` `respect_gitignore`
    /// field when the operator wants to index a vendored / gitignored
    /// subtree on purpose.
    ///
    /// Why: the historical `walkdir`-based walker ignored gitignore, which
    /// combined with the chunk budget (`TRUSTY_MAX_CHUNKS`) caused silent
    /// partial-index failures — a gitignored subtree full of minified JS
    /// would dominate the budget and the project's real source was never
    /// reached. Surfacing the toggle on the handle lets the reindex walker
    /// thread the operator's choice through to `WalkOptions`.
    /// Test: covered by `service::walker::test_walker_honors_gitignore`
    /// and the persistence-round-trip tests in `service::persistence`.
    pub respect_gitignore: bool,

    /// Whether the reindex walker dereferences symlinks during traversal.
    /// Default `false` for newly created indexes (the safe choice — symlinks
    /// escaping the root, e.g. a self-referential link or links into unrelated
    /// repos, would otherwise bloat / corrupt the index). Existing persisted
    /// indexes load with `follow_links = true` via the persistence serde
    /// default so their behaviour is unchanged on upgrade.
    ///
    /// Why: surfaced on the handle so the reindex orchestrator can thread the
    /// operator's choice through to `WalkOptions::follow_links`. Set at
    /// creation via `POST /indexes` (or the `create_index` MCP tool) and
    /// persisted to `indexes.toml` so `reindex` honours it across restarts.
    /// Test: `service::walker::test_does_not_follow_symlinked_subdirectory_by_default`
    /// and `test_follows_symlinked_subdirectory_when_enabled`, plus the
    /// persistence round-trip tests.
    pub follow_links: bool,

    /// Issue #1372: extra directory basenames pruned during the reindex walk on
    /// top of the built-in `walker::SKIP_DIRS`. Default
    /// `walker::DEFAULT_EXTRA_SKIP_DIRS` (`data`, `exports`, `output`, `reports`,
    /// `snapshots`, `results`).
    ///
    /// Why: data-heavy repos carry thousands of files under data-export
    /// directories that bloat the index without source signal. These dir names
    /// are NOT in the baseline `SKIP_DIRS` (a few projects legitimately keep
    /// source under e.g. `output/`), so they are a per-index editable default
    /// rather than a hardcoded constant.
    /// What: a `Vec<String>` threaded onto `WalkOptions::extra_skip_dirs`.
    /// Sourced from `trusty-search.yaml`'s `extra_skip_dirs:` field, the
    /// `POST /indexes` `extra_skip_dirs` field, or `PATCH /indexes/:id/config`.
    /// Test: `service::walker::test_walker_skips_default_data_dirs` plus the
    /// persistence round-trip tests.
    pub extra_skip_dirs: Vec<String>,

    /// Issue #1372: tighter size cap (bytes) applied only to data-ish file
    /// extensions (`walker::DATA_EXTS`: json/xml/txt/log) during the reindex
    /// walk. Default `walker::DEFAULT_DATA_FILE_MAX_BYTES` (64 KiB). Non-data
    /// extensions keep the global `walker::MAX_FILE_BYTES` (1 MiB) cap.
    ///
    /// Why: data exports in JSON/XML/TXT/log are typically well under 1 MiB so
    /// the global cap lets them all through; a tighter cap prunes the bulk
    /// exports while small config files of the same extension stay indexable.
    /// What: a resolved `u64` (the config-level `Option<u64>` is resolved to the
    /// default at the daemon boundary) threaded onto
    /// `WalkOptions::data_file_max_bytes`.
    /// Test: `service::walker::test_walker_applies_data_cap` plus the
    /// persistence round-trip tests.
    pub data_file_max_bytes: u64,

    /// #11655: the per-index source and office/PDF size caps.
    ///
    /// Why: a project with large documents must be able to index them
    /// without lifting the cap for every index (#11651, #11655).
    /// What: resolved from `PersistedIndex::{source,office}_file_max_bytes`
    /// (`None` = 1 MiB / 10 MiB) and read by every size gate through
    /// `WalkOptions::size_caps` and `core::extract::read_content_with_cap`.
    /// Test: `raised_source_cap_indexes_a_file_over_the_old_default`.
    pub size_caps: crate::service::size_caps::FileSizeCaps,

    /// Glob patterns matched against the *immediate subdirectory name* under
    /// `root_path`. When non-empty, the reindex walker keeps only files
    /// whose first path component (relative to `root_path`) matches one of
    /// these patterns. Issue #111.
    ///
    /// Why: large polyrepo roots (e.g. a directory of cloned Git repos) need
    /// a quick way to scope an index to a subset of sibling repositories
    /// without enumerating every absolute subtree. Glob patterns (`*` only,
    /// no `**`) match repo-name shapes like `common-*` or `acme-common*`.
    /// What: A `Vec<String>` of glob patterns; empty = scan the whole
    /// `root_path` (current behaviour, no regression).
    /// Test: `path_filter_matches_immediate_subdir` covers the glob logic;
    /// `reindex_honours_path_filter` covers the end-to-end walk.
    pub path_filter: Vec<String>,

    /// Embedded semantic fingerprint of the index's root-level metadata
    /// (`README.md`, `CLAUDE.md`, `Cargo.toml`, …) — issue #112.
    ///
    /// Why: cross-index fan-out (`POST /search`) needs a cheap way to
    /// weight or skip indexes based on query relevance to each project's
    /// description. Storing a single pre-computed embedding here lets the
    /// fan-out handler compute cosine similarity against the query
    /// embedding in O(d) per index, rather than running a full per-index
    /// search probe.
    /// What: `None` when no recognised metadata file was found (cosine
    /// weight defaults to neutral 1.0 in the router); `Some(vec)` carries a
    /// `dim`-length unit-ish vector produced by the same embedder used for
    /// chunks. Populated by [`crate::service::context_inference`] at the
    /// end of every reindex.
    /// Test: `context_embedding_*` tests in
    /// `crate::service::context_inference::tests`.
    pub context_embedding: Arc<RwLock<Option<Vec<f32>>>>,

    /// Truncated (≤500 char) human-readable preview of the metadata
    /// summary that produced [`Self::context_embedding`]. Surfaced via
    /// `GET /indexes/:id/status` for operator visibility.
    pub context_summary: Arc<RwLock<Option<String>>>,

    /// Git HEAD SHA captured at index time (issue #75).
    ///
    /// Why: lets the search response report `results_may_be_stale` by
    /// comparing the indexed SHA against the working tree's current HEAD
    /// SHA. Captured on a best-effort basis at handle registration (and
    /// refreshed by any future reindex hook); `None` outside a git repo or
    /// when `git` is unavailable.
    /// What: an `Arc<RwLock<Option<String>>>` so the daemon can update it
    /// after a successful reindex without rebuilding the handle. Reads are
    /// O(1) and lock-free in practice (read-mostly).
    /// Test: `test_results_may_be_stale_when_head_changes` (server-level
    /// integration coverage).
    pub indexed_head_sha: Arc<RwLock<Option<String>>>,

    /// Staged-pipeline opt-out (issue #109, Phase 1).
    ///
    /// Why: callers who explicitly want a "daemonized ripgrep" without the
    /// embedder cost can set this at create time. The reindex pipeline
    /// returns after Stage 1 and permanently marks the semantic + graph
    /// stages as `Skipped` so the search handler never tries to use the
    /// vector lane on this index.
    /// What: a bare `bool`, set once at `POST /indexes` and persisted to
    /// `indexes.toml` so it survives daemon restarts. Defaults to `false`.
    /// Test: `lexical_only_index_never_runs_stage_2` in
    /// `service::reindex::tests`.
    pub lexical_only: bool,

    /// Stage-1-minimal mode (issue #313): when `true`, the Phase 3 KG
    /// rebuild is skipped entirely during `spawn_reindex_with_cleanup`. The
    /// graph stage is permanently `Skipped` at registration and warm-boot.
    /// `get_call_chain` and `search_kg` return a 503 `kg_unavailable` error.
    ///
    /// Why: for pure BM25/lexical deployments the petgraph DiGraph can
    /// consume 50–100 MB of heap. Setting this flag avoids allocating the
    /// graph at all — not merely gating it at query time. Orthogonal to
    /// `lexical_only`: both flags may be set independently.
    /// What: a bare `bool`, set once at `POST /indexes` and persisted to
    /// `indexes.toml` so it survives daemon restarts. Defaults to `false`.
    /// Test: `skip_kg_index_never_runs_phase3` in `service::reindex::tests`.
    pub skip_kg: bool,

    /// Vector/semantic-suppression flag (issue #2984 Phase 1): when `true`,
    /// the embedder is never invoked for this index — the semantic stage is
    /// permanently `Skipped` and no HNSW work happens, mirroring `skip_kg`
    /// but for the embedding lane instead of the symbol graph. Orthogonal to
    /// both `skip_kg` and `lexical_only`: `skip_kg=false, skip_vector=true`
    /// is the "KG-on, vector-off" quadrant the design doc calls out.
    ///
    /// Why: embedder wedges (#1448/#1450) and EMFILE/FD pressure (#2914,
    /// #2947) are per-component operational problems; operators need to
    /// disable just the vector lane without losing KG expansion. Distinct
    /// from `lexical_only`, which suppresses BOTH semantic and graph.
    /// What: a bare `bool`, settable at `POST /indexes` create time and
    /// toggleable at runtime via `PATCH /indexes/:id/config` (issue #2984
    /// Phase 1). Persisted to `indexes.toml` so it survives daemon restarts.
    /// Defaults to `false`.
    /// Test: `skip_vector_index_never_embeds` in `service::reindex::tests`.
    pub skip_vector: bool,

    /// #8883: serve-only — this daemon serves the index but never builds it.
    ///
    /// Why: a serving instance loads a pre-built index shipped from a
    /// dedicated indexer; a local reindex is expensive and replaces it.
    /// What: read from `serve_only` on the `indexes.toml` entry at restore.
    /// When `true` every reindex claim is refused, the boot reconcile skips
    /// the index, no watcher starts, and no deferred-embed pass is queued.
    /// Search is unaffected. Defaults to `false`.
    /// Test: `crate::service::server::serve_only_8883_tests`.
    pub serve_only: bool,

    /// Deferred-embedding mode (issue #923): when `true` (the default),
    /// the fast pass (walk → chunk → BM25 → KG) runs synchronously and
    /// marks lexical + graph stages `Ready` in seconds, making the index
    /// searchable immediately. Embedding (semantic stage) is deferred to a
    /// background job that runs after the fast pass completes.
    ///
    /// Why: on large repos the ONNX embedding pass dominates reindex time
    /// (minutes), blocking all search while BM25+KG — which finish in
    /// seconds — are ready. With `defer_embed=true`, users can search the
    /// index immediately while semantic vectors are filled in the background.
    ///
    /// What: a bare `bool`, set once at `POST /indexes` and persisted to
    /// `indexes.toml` so it survives daemon restarts. Defaults to `true`.
    /// Opt out with `defer_embed: false` to force the old synchronous full
    /// index (semantic Ready before the call returns).
    ///
    /// Note: has no effect when `lexical_only=true` — that flag permanently
    /// skips semantic regardless.
    ///
    /// Test: see `service::reindex::tests::defer_embed_*`.
    pub defer_embed: bool,

    /// Per-stage lifecycle state surface for the staged pipeline (issue #109).
    ///
    /// Why: search handler reads this to compute `search_capabilities` and
    /// skip lanes whose stage is not yet ready; reindex task flips states
    /// without rebuilding the handle.
    /// What: `IndexStages` with three `StageState` slots (lexical/semantic/
    /// graph). `lexical_only` pre-sets semantic+graph to `Skipped`.
    /// Test: `stage_status_capabilities_*` (registry) and
    /// `service::reindex::tests::stage_*` (e2e).
    pub stages: Arc<RwLock<IndexStages>>,

    /// RFC-3339 timestamp stamped at reindex-complete time (issue #878).
    ///
    /// Why: `index_disk_and_mtime` only checks the legacy global data dir;
    /// colocated and freshly-created indexes return `null`. In-memory stamping
    /// is storage-agnostic and always non-null after a successful reindex.
    /// What: `Arc<RwLock<Option<String>>>` written alongside `indexed_head_sha`
    /// on success. `None` for unindexed / warm-booted handles (status endpoint
    /// falls back to disk mtime). `Some(rfc3339)` after first completed pass.
    /// Test: `last_indexed_stamped_after_reindex` in `service::reindex::tests`.
    pub last_indexed_at: Arc<RwLock<Option<String>>>,

    /// Stage-2 backpressure notifier (issue #109, Phase 1 stub).
    ///
    /// Why: search arrivals ping this to let the embedder briefly yield,
    /// keeping query latency responsive during concurrent reindexes.
    /// What: `Arc<tokio::sync::Notify>` — `notify_one` from handlers.
    /// Test: not directly tested; latency tests cover regression.
    pub search_pressure: Arc<tokio::sync::Notify>,

    /// Walk diagnostic snapshot (issue #280).
    ///
    /// Why: zero-chunk reindexes need per-walk context (errors, file
    /// counts) surfaced in `GET /indexes/:id/status`.
    /// What: `Arc<RwLock<WalkDiagnostics>>` — written at walk start/end,
    /// read by the HTTP handler without holding the reindex lock.
    /// Test: `walk_diagnostics_populated_after_reindex` (reindex tests).
    pub walk_diagnostics: Arc<tokio::sync::RwLock<WalkDiagnostics>>,

    /// #6524: this index's embedding pause gate.
    ///
    /// Why: embedding is the heavy stage and the owner ruling scoped the pause
    /// to it alone. The gate lives on the handle because the handle is the only
    /// thing every embedding call site holds — the deferred-embed queue task,
    /// the catch-up pass, and the full-pipeline batch loop all reach an index
    /// through it and none of them can see `SearchAppState`.
    /// What: `Arc<EmbeddingPause>`, so a handle rebuilt by
    /// `PATCH /indexes/:id/config` keeps the live flag (`Arc::clone`, never
    /// replaced) exactly as `stages` does. IN-MEMORY ONLY — a pause does not
    /// survive a daemon restart, and nothing persists it.
    /// Test: `service::reindex::embed_pause_tests`.
    pub embedding_pause: Arc<crate::core::embed_pause::EmbeddingPause>,

    /// #6524: bounded ring of this index's recent watcher-observed changes.
    ///
    /// Why: the watcher applied every change and discarded it, so nothing could
    /// answer "what changed lately in this repo" — the question an operator
    /// asks first when a paused index's backlog is growing.
    /// What: `Arc<FileEventFeed>`, populated by `service::watch_loop` and served
    /// by the `search.index.file_events` stream. Bounded at
    /// `file_events::FILE_EVENT_CAPACITY`, in-memory only.
    /// Test: `core::file_events::file_events_tests::the_ring_keeps_the_newest_events_in_order`;
    /// `service::rpc::streams::tests::file_events_replays_the_ring_then_streams_live`
    /// drives the stream over the socket.
    pub file_events: crate::core::file_events::SharedFileEventFeed,
}

/// Diagnostic snapshot of the most recent walk (issue #280).
///
/// Why: expose enough information in `GET /indexes/:id/status` for
/// operators to diagnose why a reindex produced zero chunks.
/// What: four fields — timestamp, file counts, and first error — updated
/// atomically at walk start and walk end.  All fields use `Option` and
/// `#[serde(default)]` for backward compatibility when loading old persisted
/// index records.
/// Test: `walk_diagnostics_populated_after_reindex` and
/// `walk_diagnostics_error_captured_on_failure` in `service::reindex::tests`.
#[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize)]
pub struct WalkDiagnostics {
    /// RFC-3339 timestamp of when the most recent walk began.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_walk_started_at: Option<String>,
    /// Number of files the walker observed (before hash-skip / minified
    /// filtering).
    #[serde(default)]
    pub last_walk_files_seen: u64,
    /// Number of files skipped by the walker (gitignore, binary, oversize,
    /// SKIP_DIRS, etc.).  This is the `skipped_dirs` counter returned by
    /// `walk_source_files_with_options`.
    #[serde(default)]
    pub last_walk_files_skipped: u64,
    /// Human-readable error string if the walk aborted with a top-level
    /// error.  `None` on a clean walk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_walk_error: Option<String>,
    /// #10692: the last walk was refused over the index budget, so the corpus
    /// is stale even when every lane still reads Ready. Cleared at walk start.
    /// Test: `refused_walk_keeps_ready_stages_ready` in `tests/index_budget_env.rs`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub walk_refused: bool,
    /// #7434: index roots absent (or not directories) at the last walk.
    ///
    /// Why: a multi-root index whose additional root is unmounted still walks
    /// its other roots and reports success; naming the absent root makes the
    /// gap visible on `GET /indexes/:id/status`. An absent PRIMARY root keeps
    /// the existing zero-file failure path.
    /// Test: `walk_records_a_missing_additional_root`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_index_roots: Vec<String>,
    /// #13873: roots, include paths and directories the last walk could not
    /// read. Their stored chunks are kept, and a forced run is refused.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unread_locations: Vec<String>,
    /// #11651: files the last walk refused for size, at most
    /// [`MAX_SKIPPED_FILE_RECORDS`] entries; in memory only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_files: Vec<SkippedFile>,
    /// #11651: every file the last walk refused for size, including those
    /// past the `skipped_files` cap.
    #[serde(default)]
    pub skipped_for_size_total: u64,
    /// #13137: cloud-only (dataless) files the last walk skipped unread.
    #[serde(default)]
    pub skipped_cloud_only_total: u64,
    /// #13170: every file the last walk (and hydrate phase) left out, by
    /// reason: `cloud_only`, `download_timeout`, `download_error`, `budget`,
    /// `disk_floor`, `not_yet_downloaded`, `exceeds_size_limit`,
    /// `unsupported_extension` (files only; its bytes stay 0).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub skipped_by_reason: std::collections::BTreeMap<String, ReasonTally>,
}

/// #13170: files and bytes skipped for one reason.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ReasonTally {
    pub files: u64,
    pub bytes: u64,
}

/// #11651: most `WalkDiagnostics::skipped_files` entries kept per walk.
pub const MAX_SKIPPED_FILE_RECORDS: usize = 100;

/// #11651: why the walker refused a file it would otherwise index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    /// Larger than the walker's size cap for the file's extension.
    ExceedsSizeLimit,
}

/// #11651: one file the walk refused, as `index_status` reports it.
///
/// `path` is absolute, the form the walker emits and a search hit's `file`
/// carries.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SkippedFile {
    pub path: String,
    pub size_bytes: u64,
    pub reason: SkipReason,
}

impl WalkDiagnostics {
    /// #10692: a new walk starts with no error and no refusal on record.
    pub fn clear_walk_outcome(&mut self) {
        self.last_walk_error = None;
        self.walk_refused = false;
    }

    /// #10692: record an over-budget refusal; `/health` and status read it.
    pub fn record_refusal(&mut self, reason: String) {
        self.last_walk_error = Some(reason);
        self.walk_refused = true;
    }

    /// #13170: replace the per-reason skip report with the walk's.
    ///
    /// What: `exceeds_size_limit` from `oversized`, `cloud_only` from the
    /// dataless files, `unsupported_extension` as a file count; zero counts
    /// are left out.
    /// Test: `opted_root_downloads_and_indexes`, `skip_summary_note_lists_each_reason`.
    pub fn record_skip_reasons(
        &mut self,
        oversized: &[(std::path::PathBuf, u64)],
        cloud_only: &[(std::path::PathBuf, u64)],
        unsupported_ext: usize,
    ) {
        self.skipped_by_reason.clear();
        for (path_list, key) in [
            (oversized, "exceeds_size_limit"),
            (cloud_only, "cloud_only"),
        ] {
            for (_, len) in path_list {
                self.add_skip(key, 1, *len);
            }
        }
        self.add_skip("unsupported_extension", unsupported_ext as u64, 0);
    }

    /// #13170: add `files` and `bytes` to `reason`; zero files adds nothing.
    pub fn add_skip(&mut self, reason: &str, files: u64, bytes: u64) {
        if files == 0 {
            return;
        }
        let tally = self
            .skipped_by_reason
            .entry(reason.to_string())
            .or_default();
        tally.files += files;
        tally.bytes = tally.bytes.saturating_add(bytes);
    }

    /// #13170: the one-line summary, e.g. `budget 3 (12 MB), cloud_only 2 (1 MB)`.
    pub fn skip_summary(&self) -> String {
        summarize_skips(&self.skipped_by_reason)
    }

    /// #11651: replace the size-skip record with `oversized` (path, bytes).
    ///
    /// Why: a file over the size cap is never indexed and was invisible.
    /// What: keeps the first [`MAX_SKIPPED_FILE_RECORDS`] entries and the
    /// full count.
    /// Test: `size_skips_are_capped_with_a_full_total`.
    pub fn record_size_skips(&mut self, oversized: &[(std::path::PathBuf, u64)]) {
        self.skipped_for_size_total = oversized.len() as u64;
        self.skipped_files = oversized
            .iter()
            .take(MAX_SKIPPED_FILE_RECORDS)
            .map(|(path, size_bytes)| SkippedFile {
                path: path.display().to_string(),
                size_bytes: *size_bytes,
                reason: SkipReason::ExceedsSizeLimit,
            })
            .collect();
    }
}

impl IndexHandle {
    /// Construct a handle with empty filter/domain fields. Convenience for the
    /// many call sites (warm-boot, tests) that don't carry repo-level config.
    ///
    /// `include_docs` defaults to `true` (issue #118) so the bare handle
    /// matches the documented v0.8.3 walk-time behaviour — `mode=text`
    /// works out of the box, and `mode=code` results stay clean via the
    /// post-RRF `is_allowed_for_mode` filter.
    pub fn bare(
        id: IndexId,
        indexer: Arc<RwLock<CodeIndexer>>,
        root_path: std::path::PathBuf,
    ) -> Self {
        Self {
            id,
            indexer,
            root_path,
            // #7434: a bare handle is single-root.
            additional_roots: Vec::new(),
            include_paths: Vec::new(),
            exclude_globs: Vec::new(),
            extensions: Vec::new(),
            extra_extensions: Vec::new(),
            domain_terms: Vec::new(),
            include_docs: true,
            respect_gitignore: true,
            // Bare handles mirror the legacy pre-`follow_links` behaviour
            // (symlinks were followed unconditionally), matching the
            // persistence serde default for indexes that predate the field.
            follow_links: true,
            extra_skip_dirs: crate::service::walker::default_extra_skip_dirs(),
            data_file_max_bytes: crate::service::walker::DEFAULT_DATA_FILE_MAX_BYTES,
            size_caps: crate::service::size_caps::FileSizeCaps::default(),
            path_filter: Vec::new(),
            context_embedding: Arc::new(RwLock::new(None)),
            context_summary: Arc::new(RwLock::new(None)),
            indexed_head_sha: Arc::new(RwLock::new(None)),
            last_indexed_at: Arc::new(RwLock::new(None)),
            lexical_only: false,
            skip_kg: false,
            skip_vector: false,
            serve_only: false,
            defer_embed: true,
            stages: Arc::new(RwLock::new(IndexStages::default())),
            search_pressure: Arc::new(tokio::sync::Notify::new()),
            walk_diagnostics: Arc::new(tokio::sync::RwLock::new(WalkDiagnostics::default())),
            // #6524: a fresh handle starts un-paused with an empty feed.
            embedding_pause: Arc::new(crate::core::embed_pause::EmbeddingPause::new()),
            file_events: Arc::new(crate::core::file_events::FileEventFeed::new()),
        }
    }

    /// #7434: this index's root table — primary first, then the additional
    /// roots in the order the corpus-path encoding numbers them.
    pub fn roots(&self) -> crate::core::index_roots::IndexRoots {
        crate::core::index_roots::IndexRoots::new(
            self.root_path.clone(),
            self.additional_roots.clone(),
        )
    }
}

/// Match a file path against a set of glob patterns applied to the immediate
/// subdirectory of `root_path` (issue #111).
///
/// Why: `path_filter` on a registered index lets callers restrict indexing
/// to a subset of immediate subdirectories — usually repo names inside a
/// polyrepo. The match runs against the *first path component* of
/// `path.strip_prefix(root_path)` so the filter never has to know about
/// the deeper file tree.
/// What: returns `true` when `patterns` is empty (no filtering) or when at
/// least one pattern in `patterns` matches the immediate subdir's basename
/// via `glob::Pattern` (`*` wildcards, no `**`). Files that live directly in
/// `root_path` (depth 0) are kept only if a pattern equals `"."` or matches
/// the empty string — typically they aren't there for polyrepo layouts but
/// we err on the side of keeping them when no pattern is supplied.
/// Test: `path_filter_matches_immediate_subdir` in this module.
pub fn path_matches_filter(
    path: &std::path::Path,
    root_path: &std::path::Path,
    patterns: &[String],
) -> bool {
    if patterns.is_empty() {
        return true;
    }
    let Ok(rel) = path.strip_prefix(root_path) else {
        // Path is outside the configured root; treat as non-match so the
        // walker drops it.
        return false;
    };
    let first_component = rel.components().next().and_then(|c| c.as_os_str().to_str());
    let Some(subdir) = first_component else {
        return false;
    };
    for pat in patterns {
        let Ok(pattern) = glob::Pattern::new(pat) else {
            // Malformed pattern: log once via tracing and fall back to a
            // literal string compare so a typo doesn't silently drop every
            // file.
            tracing::warn!("path_filter pattern '{pat}' is not a valid glob; using exact match");
            if pat == subdir {
                return true;
            }
            continue;
        };
        if pattern.matches(subdir) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// Verify the glob matcher only inspects the *first* path component
    /// (the immediate subdir name) and supports `*` wildcards.
    #[test]
    fn path_filter_matches_immediate_subdir() {
        let root = PathBuf::from("/data/repos");

        // Empty pattern set ⇒ everything passes.
        assert!(path_matches_filter(
            &PathBuf::from("/data/repos/anything/src/lib.rs"),
            &root,
            &[],
        ));

        // Exact match on immediate subdir.
        let patterns = vec!["acme-common".to_string()];
        assert!(path_matches_filter(
            &PathBuf::from("/data/repos/acme-common/src/lib.rs"),
            &root,
            &patterns,
        ));
        assert!(!path_matches_filter(
            &PathBuf::from("/data/repos/other/src/lib.rs"),
            &root,
            &patterns,
        ));

        // Glob wildcard with `*`.
        let patterns = vec!["common-*".to_string(), "acme-common*".to_string()];
        assert!(path_matches_filter(
            &PathBuf::from("/data/repos/common-utils/foo.rs"),
            &root,
            &patterns,
        ));
        assert!(path_matches_filter(
            &PathBuf::from("/data/repos/acme-common-events/lib.rs"),
            &root,
            &patterns,
        ));
        assert!(!path_matches_filter(
            &PathBuf::from("/data/repos/totally-other/lib.rs"),
            &root,
            &patterns,
        ));

        // Path outside root → not matched.
        assert!(!path_matches_filter(
            &PathBuf::from("/elsewhere/acme-common/lib.rs"),
            &root,
            &patterns,
        ));
    }

    /// Multiple matching patterns: any one match is enough.
    #[test]
    fn path_filter_matches_any_pattern() {
        let root = PathBuf::from("/repos");
        let patterns = vec!["api".to_string(), "frontend".to_string()];
        assert!(path_matches_filter(
            &PathBuf::from("/repos/api/handlers.rs"),
            &root,
            &patterns,
        ));
        assert!(path_matches_filter(
            &PathBuf::from("/repos/frontend/app.tsx"),
            &root,
            &patterns,
        ));
        assert!(!path_matches_filter(
            &PathBuf::from("/repos/docs/README.md"),
            &root,
            &patterns,
        ));
    }

    /// Issue #109 Phase 1: `search_capabilities` grows monotonically as
    /// stages advance from `Pending` → `Ready`. Mirrors the wire contract
    /// the search handler relies on for graceful degradation.
    #[test]
    fn stage_status_capabilities_grow_with_stages() {
        let mut stages = IndexStages::default();
        // All pending → no capabilities.
        assert!(stages.search_capabilities().is_empty());
        assert_eq!(stages.lifecycle_status(), "created");

        // Lexical ready → bm25 + literal + exact_match.
        stages.lexical.status = StageStatus::Ready;
        let caps = stages.search_capabilities();
        assert_eq!(caps, vec!["bm25", "literal", "exact_match"]);
        assert_eq!(stages.lifecycle_status(), "indexed_lexical");

        // + semantic ready → adds vector.
        stages.semantic.status = StageStatus::Ready;
        let caps = stages.search_capabilities();
        assert!(caps.contains(&"vector"));
        assert!(!caps.contains(&"kg"));
        assert_eq!(stages.lifecycle_status(), "indexed_vector");

        // + graph ready → adds kg, top-level ready.
        stages.graph.status = StageStatus::Ready;
        let caps = stages.search_capabilities();
        assert!(caps.contains(&"kg"));
        assert_eq!(stages.lifecycle_status(), "ready");
    }

    /// `lexical_only` indexes pre-mark semantic + graph as `Skipped`. The
    /// lifecycle status must report `ready` once stage 1 finishes, NOT
    /// `indexed_lexical` (which would imply more stages are coming).
    #[test]
    fn stage_status_lexical_only_treats_skipped_as_terminal() {
        let stages = IndexStages {
            lexical: StageState {
                status: StageStatus::Ready,
                ..Default::default()
            },
            semantic: StageState::skipped(),
            graph: StageState::skipped(),
        };
        // Lexical-only index: search_capabilities should be lexical-only.
        let caps = stages.search_capabilities();
        assert_eq!(caps, vec!["bm25", "literal", "exact_match"]);
        assert!(!caps.contains(&"vector"));
        assert!(!caps.contains(&"kg"));
        // And the top-level status reflects terminal completion.
        assert_eq!(stages.lifecycle_status(), "ready");
    }

    /// Issue #1870: `any_failed` is the predicate `/health` scans every handle
    /// with. It must be false for every non-failed combination and true the
    /// instant any single lane fails — and stay consistent with
    /// `lifecycle_status`, which reports `"failed"` under the same condition.
    #[test]
    fn any_failed_matches_lifecycle_failed() {
        // No lane failed → any_failed is false across the lifecycle.
        let mut stages = IndexStages::default();
        assert!(!stages.any_failed());
        stages.lexical.status = StageStatus::Ready;
        stages.semantic.status = StageStatus::Ready;
        stages.graph.status = StageStatus::Ready;
        assert!(!stages.any_failed());
        assert_ne!(stages.lifecycle_status(), "failed");

        // Each lane failing in isolation trips both any_failed and lifecycle.
        for stages in [
            IndexStages {
                lexical: StageState::failed("boom"),
                ..Default::default()
            },
            IndexStages {
                semantic: StageState::failed("boom"),
                ..Default::default()
            },
            IndexStages {
                graph: StageState::failed("boom"),
                ..Default::default()
            },
        ] {
            assert!(stages.any_failed());
            assert_eq!(stages.lifecycle_status(), "failed");
        }
    }

    /// In-progress lexical → top-level status is `walking`. The search
    /// handler treats this as "no capabilities available yet" and falls
    /// back to grep.
    #[test]
    fn stage_status_walking_during_stage_1() {
        let mut stages = IndexStages::default();
        stages.lexical.status = StageStatus::InProgress;
        assert_eq!(stages.lifecycle_status(), "walking");
        assert!(stages.search_capabilities().is_empty());
    }

    /// Malformed glob pattern: falls back to literal match so a typo never
    /// silently drops every file. The non-matching path still returns false.
    #[test]
    fn path_filter_malformed_pattern_falls_back_to_exact() {
        let root = PathBuf::from("/r");
        // `[` opens a glob character class that is never closed.
        let patterns = vec!["[unclosed".to_string()];
        assert!(path_matches_filter(
            &PathBuf::from("/r/[unclosed/file.rs"),
            &root,
            &patterns,
        ));
        assert!(!path_matches_filter(
            &PathBuf::from("/r/other/file.rs"),
            &root,
            &patterns,
        ));
    }
}

/// Machine-wide index registry. DashMap = concurrent, shard-locked.
/// Multiple axum handlers can read different indexes simultaneously.
#[derive(Default, Clone)]
pub struct IndexRegistry {
    indexes: Arc<DashMap<IndexId, Arc<IndexHandle>>>,
}

impl IndexRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, handle: IndexHandle) -> Arc<IndexHandle> {
        let handle = Arc::new(handle);
        self.indexes.insert(handle.id.clone(), Arc::clone(&handle));
        handle
    }

    pub fn get(&self, id: &IndexId) -> Option<Arc<IndexHandle>> {
        self.indexes.get(id).map(|r| Arc::clone(&*r))
    }

    pub fn list(&self) -> Vec<IndexId> {
        self.indexes.iter().map(|r| r.key().clone()).collect()
    }

    /// Return all registered handles as `Arc<IndexHandle>` values.
    ///
    /// Why: `GET /indexes?format=tree` needs the `root_path` of every handle to
    /// build the hierarchy entries; iterating by ID + `get()` would require
    /// a separate lock acquisition per entry.  A single shard-iteration pass is
    /// cheaper and avoids re-cloning the ID vector.
    /// What: iterates the DashMap once, cloning each `Arc<IndexHandle>`.
    /// Test: implied by `list_indexes_tree_format_shape` server tests.
    pub fn list_handles(&self) -> Vec<Arc<IndexHandle>> {
        self.indexes.iter().map(|r| Arc::clone(&*r)).collect()
    }

    /// Drop an index from the registry. Returns true if the entry existed.
    ///
    /// Why: `DELETE /indexes/:id` (admin UI) needs a way to evict an index
    /// without restarting the daemon.
    /// What: shard-locked remove via DashMap; the previous `Arc<IndexHandle>`
    /// is dropped when the last reader finishes (RwLock readers from in-flight
    /// search requests keep it alive briefly, which is safe).
    /// Test: register → unregister → get returns None.
    pub fn unregister(&self, id: &IndexId) -> bool {
        self.indexes.remove(id).is_some()
    }

    /// Atomically remove an index and return its handle in one shard-locked
    /// DashMap operation.
    ///
    /// Why (issue #1097 / #1090 atomicity): the old two-step `get()` +
    /// `unregister()` held two separate shard locks, leaving a TOCTOU window
    /// where a concurrent PATCH could replace the handle and cause DELETE to
    /// clean up the wrong root from roots.toml. `DashMap::remove` holds the
    /// shard lock across both lookup and removal, eliminating the race.
    ///
    /// What: wraps `DashMap::remove`; returns `(true, Some(handle))` when the
    /// id was present, `(false, None)` otherwise.
    /// Test: `registry_remove_and_get_returns_handle_atomically` in
    /// `service::server::state_tests`.
    pub fn remove_and_get(&self, id: &IndexId) -> (bool, Option<Arc<IndexHandle>>) {
        match self.indexes.remove(id) {
            Some((_k, handle)) => (true, Some(handle)),
            None => (false, None),
        }
    }

    /// Re-insert an already-constructed `Arc<IndexHandle>` verbatim.
    ///
    /// Why (issue #3995 round 4 HIGH): `cold_park_index` must be able to hand
    /// a handle it just (wrongly) removed back to the registry when it
    /// discovers — via `Arc::ptr_eq` — that the handle was NOT the one it
    /// originally observed (a concurrent create/relocate/reindex-override
    /// swapped in a fresh registration in the race window). `register(handle:
    /// IndexHandle)` cannot be reused for this: it takes ownership of a plain
    /// `IndexHandle` and always mints a brand-new `Arc`, which (a) requires
    /// `IndexHandle: Clone` (it isn't, deliberately — its fields are the
    /// shared mutable state) and (b) would change the handle's `Arc` identity
    /// out from under any other code that already captured the original
    /// `Arc` (e.g. an in-flight search request), silently breaking future
    /// `Arc::ptr_eq` comparisons against it. `restore` inserts the exact same
    /// `Arc` back under its own id — identity-preserving, zero-copy.
    /// What: `DashMap::insert` keyed by `handle.id`. Overwrites whatever is
    /// currently registered under that id (mirrors `register`'s replace
    /// semantics) — callers are responsible for only calling this when they
    /// know the overwrite is correct (i.e., right after their own
    /// `remove_and_get` of that same id).
    /// Test: `cold_park_index_restores_concurrently_swapped_handle_instead_of_orphaning`
    /// in `service::lazy_loader::residency::tests`.
    pub fn restore(&self, handle: Arc<IndexHandle>) {
        self.indexes.insert(handle.id.clone(), handle);
    }

    pub fn len(&self) -> usize {
        self.indexes.len()
    }
    pub fn is_empty(&self) -> bool {
        self.indexes.is_empty()
    }
}

/// #13170: `reason files (size)` pairs joined by commas, largest count first.
///
/// Test: `opted_root_downloads_and_indexes`, `skip_summary_note_lists_each_reason`.
pub fn summarize_skips(map: &std::collections::BTreeMap<String, ReasonTally>) -> String {
    let mut rows: Vec<(&String, &ReasonTally)> = map.iter().collect();
    rows.sort_by(|a, b| b.1.files.cmp(&a.1.files).then(a.0.cmp(b.0)));
    rows.iter()
        .map(|(reason, t)| match t.bytes {
            0 => format!("{reason} {}", t.files),
            b => format!("{reason} {} ({:.1} MB)", t.files, b as f64 / 1_048_576.0),
        })
        .collect::<Vec<_>>()
        .join(", ")
}
