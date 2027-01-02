//! Background startup tasks for the `trusty-memory` daemon binary.
//!
//! Why: split out of `main.rs` in #4678, which pushed that file to 510 SLOC
//! against the 500 cap. This function was the largest self-contained unit
//! there and depends only on the public `trusty_memory` surface, so it moves
//! without touching the CLI definition or the dispatch table.
//! What: `daemon_state` — the daemon's `AppState` builder chain (moved here
//! for #9143, which pushed `main.rs` past the cap again) — and
//! `spawn_startup_tasks` — the #6820 machine-tier log line, embedder
//! warm-up, palace hydration, dream scheduler, BM25 sweeps, alias discovery,
//! update check, and the pin scan.
//! Test: `startup_task_tests::spawn_startup_tasks_populates_pin_map`.

use std::path::{Path, PathBuf};

use trusty_memory::AppState;

/// Build the daemon `AppState` once — the builder chain is identical for the
/// fixed-port and dynamic/foreground HTTP paths.
///
/// Why: issue #1487: `with_writer_intent()` MUST come first (it replaces the
/// registry) and run before `spawn_startup_tasks` hydration so palace redb
/// files open as `Writer` — a second daemon instance then fails loud instead
/// of silently degrading to read-only snapshot mode. Bug-reporting #478 wires
/// the ErrorStore; #156/#193 opt into the BM25 lexical lane when enabled.
/// Issue #2223: `with_multi_tenant_mode_from_env()` reads
/// `TRUSTY_MEMORY_MULTI_TENANT=1` and was defined + unit-tested (issue
/// #1714 / PR #2221) but never called here, so the opt-in authz seam was
/// dead in the shipped binary. Wiring it here is additive-only: default
/// (unset) preserves today's single-tenant behaviour exactly. #9143: this is
/// the only reader of `TRUSTY_MEMORY_RULINGS_PALACES`; `AppState::new` reads
/// no environment, so test states stay hermetic.
/// What: `AppState::new(data_root)` plus the daemon's builders, in order.
/// `data_dir` is the data dir `main` resolved; the scope gate reads it.
pub(crate) fn daemon_state(
    data_dir: &Path,
    data_root: PathBuf,
    palace: Option<String>,
    log_buffer: trusty_common::log_buffer::LogBuffer,
    error_store: trusty_common::error_capture::ErrorStore,
) -> AppState {
    AppState::new(data_root)
        .with_writer_intent()
        .with_default_palace(palace)
        .with_log_buffer(log_buffer)
        .with_error_store(error_store)
        .with_bm25_lane_from_env()
        .with_multi_tenant_mode_from_env()
        .with_rulings_palaces_from_env()
        // #14699: the project-scope gate, from `<data dir>/scope.toml`; the
        // dir `main` already resolved, so the gate cannot go missing.
        .with_scope_from_data_dir(data_dir)
}

/// Why: startup tasks (palace hydration, alias discovery, pin scan, and the
///      issue-#1529 autonomous dream scheduler) are the same regardless of
///      whether HTTP binds to a fixed or dynamic port; keeping the logic in
///      a single helper means a new startup task only has to be added in one
///      place. Previously, `load_palaces_from_disk` was awaited synchronously
///      before binding the HTTP listener — a single broken `kg.db` (stale WAL
///      sidecar, corrupt file, permissions) could stall hydration for seconds
///      per palace, deferring `/health` becoming reachable until every palace
///      had been visited. The dashboard, MCP clients, and `launchctl`
///      health-probes all interpret that as "the daemon is dead", so the launchd
///      job thrashes and operators see no useful output. Spawning hydration as a
///      background task lets the HTTP server bind immediately; palaces appear in
///      `palace_list` and the dashboard as each one finishes opening.
///      Per-palace failures are already logged and skipped inside
///      `load_palaces_from_disk` so a single bad `kg.db` can never abort the
///      daemon.
/// What: clones `state` (cheap — `AppState` derives `Clone` with `Arc`-wrapped
///       internals) and spawns a background task that:
///       (1) hydrates persisted palaces from disk with timing logs;
///       (2) once palaces are live, kicks off issue-#42 alias auto-discovery
///           against the cwd targeting the default palace (if configured);
///       (3) runs the issue-#470 single-pass pin scan and populates
///           `AppState::pin_project_map` (scan-only — NO palace opens);
///       (4) [issue #1529] spawns per-palace autonomous dream loops via
///           `dream_scheduler::spawn_dream_scheduler` wired to a watch channel
///           that the `spawn_shutdown_bridge` task flips on SIGTERM/SIGINT.
///       Returns immediately — all spawned tasks run concurrently with the HTTP
///       listener bind.
/// Test: `spawn_startup_tasks_populates_pin_map` verifies the scan path runs
///       and populates the map; the log emission is confirmed by the throwaway
///       daemon run documented in the session notes.
pub(crate) fn spawn_startup_tasks(state: &AppState) {
    // #6820: report the detected machine tier before hydration starts, and warn
    // when the host is below the documented 16 GB minimum. Nothing is retuned off
    // it yet — #6823 is what makes `max_open_palaces` read `state.machine.tier`.
    log_machine_budget(&state.machine);
    log_palace_root(&state.data_root);

    // Issue #1529: build watch channel for the autonomous dream scheduler.
    // The sender (`dtx`) is intentionally held here and moved into the
    // hydration task — the shutdown bridge is only wired AFTER
    // `spawn_dream_scheduler` returns. This ordering guarantee prevents a
    // shutdown-race where a SIGTERM that arrives during hydration could flip
    // the watch to `true` before any dream loops are spawned, causing every
    // newly-spawned loop to exit immediately on its first iteration. By
    // spawning the bridge after the loops exist, early-SIGTERM during hydration
    // is still safe: the loops will see the `true` value on their first poll
    // and shut down cleanly, which is the correct behaviour. Normal startup
    // (no early SIGTERM) is unaffected because the bridge task cannot fire
    // until `trusty_common::shutdown_signal()` resolves.
    let (dtx, dream_shutdown_rx) = trusty_memory::dream_scheduler::make_shutdown_watch();
    // Issue #906 / #910 / #911: eager embedder warm-up.
    // Spawn BEFORE the palace hydration task so the CoreML / CUDA cold compile
    // (30-120 s on first run) races ahead concurrently and the warm embedder
    // is likely ready by the time the first `memory_remember` / `memory_recall`
    // arrives.
    //
    // On SUCCESS flip `daemon_readiness` to `Ready` so the recall handlers in
    // `tools/memory_ops.rs` switch from the BM25/L0/L1-only fallback to full
    // vector-backed recall (issue #1970; formerly issue #911's hard-error
    // preflight, which blocked writes/reads outright while Warming — replaced
    // by graceful degradation that mirrors trusty-search's staged pipeline).
    //
    // On FAILURE: log at ERROR, leave state as `Warming`.  The lazy-init path
    // in `shared_embedder()` will retry on the first real request (and the
    // bounded timeout there means it will fail fast, not hang). Writes still
    // succeed while Warming — they defer embedding to a background task
    // (see `PalaceHandle::remember_with_options` / `defer_embedding`).
    let warmup_state = state.clone();
    tokio::spawn(async move {
        let ws = std::time::Instant::now();
        tracing::info!("starting background embedder warm-up (issues #906/#910)");
        match trusty_memory::engine::retrieval::shared_embedder().await {
            Ok(_) => {
                let elapsed_ms = ws.elapsed().as_millis() as u64;
                tracing::info!(
                    elapsed_ms,
                    "background embedder warm-up complete; daemon is now Ready (issues #910/#911)"
                );
                warmup_state.set_ready();
            }
            Err(e) => {
                tracing::error!(
                    elapsed_ms = ws.elapsed().as_millis() as u64,
                    "background embedder warm-up failed (daemon stays Warming; \
                     memory ops will return a bounded error on first request): {e:#}"
                );
                // #9275: lets palace_verify_embedded say "failed", not "warming".
                let _ = warmup_state.embedder_warm_failure.set(format!("{e:#}"));
            }
        }
    });

    // #4001: sweep palace handle locks in the background, so a lock held by an
    // untracked holder (a dream cycle) has aged by the time doctor reads health.
    trusty_memory::lock_stall::spawn_lock_stall_ticker(
        std::sync::Arc::clone(&state.lock_stalls),
        std::sync::Arc::clone(&state.registry),
        trusty_memory::lock_stall::probe_interval(state.wedge_threshold),
    );

    let bg_state = state.clone();
    tokio::spawn(async move {
        let started = std::time::Instant::now();
        tracing::info!("starting background palace hydration");
        match bg_state.load_palaces_from_disk().await {
            Ok(count) => tracing::info!(
                elapsed_ms = started.elapsed().as_millis() as u64,
                "background palace hydration complete: {count} palaces loaded"
            ),
            Err(e) => tracing::error!(
                elapsed_ms = started.elapsed().as_millis() as u64,
                "background palace hydration failed: {e:#}"
            ),
        }

        // Issue #1529: spawn per-palace autonomous dream loops after hydration.
        // ORDERING GUARANTEE: spawn_dream_scheduler is called first, then the
        // shutdown bridge is wired. This ensures the bridge cannot pre-cancel
        // the loops: loops are created with receivers pointing to a watch that
        // is still `false`, so they will do their first sleep before the bridge
        // could ever flip the value.
        // Spawn all background maintenance loops (dream scheduler + idle-to-disk
        // eviction ticker) and the shutdown bridge in one call — see
        // `spawn_background_maintenance` for the #1529 ordering guarantee and the
        // idle-to-disk RAM-reclaim rationale.
        // #8246: a dream merge rewrites drawer text; queue its palace for BM25 repair.
        let n = trusty_memory::dream_scheduler::spawn_background_maintenance(
            &bg_state.registry,
            dream_shutdown_rx,
            dtx,
            trusty_memory::bm25_repair::dream_repair_hook(&bg_state),
        );
        tracing::info!(loops = n, "dream_scheduler: {n} loop(s) running (#1529)");

        // BM25 backfill sweep. A no-op while the lexical lane is off, which is
        // every deployment until the default is flipped: `spawn_startup_backfill`
        // returns immediately when `bm25_client` is `None`.
        trusty_memory::bm25_backfill::spawn_startup_backfill(&bg_state);

        // BM25 coverage repair sweep. The write path drops on a full queue,
        // and before this the only thing that repaired a drop was the next
        // daemon restart — so the "drops are recoverable" trade was not true
        // of the running process. Also a no-op while the lane is off.
        trusty_memory::bm25_repair::spawn_repair_sweep(&bg_state);

        // Issue #42: once palaces are live, kick off auto-discovery against
        // cwd targeting the default palace (if configured). Without a default
        // palace there's no obvious destination, so skip — explicit MCP
        // `discover_aliases` calls still work.
        if let Some(palace) = bg_state.default_palace.clone()
            && let Ok(cwd) = std::env::current_dir()
        {
            bg_state.spawn_alias_discovery(palace, cwd);
        }
        // Issue #537: throttled startup update check. Runs once per 24h (on-disk
        // cache). Result stored in AppState::update_available for /health.
        // Non-blocking: failure degrades to "no update info" — never aborts startup.
        {
            let update_available = bg_state.update_available.clone();
            tokio::spawn(async move {
                let crate_name = env!("CARGO_PKG_NAME");
                let current = env!("CARGO_PKG_VERSION");
                if let Some(info) =
                    trusty_common::update::check_throttled(crate_name, current).await
                {
                    tracing::info!(
                        latest = %info.latest,
                        "update available: {}",
                        trusty_common::update::notice(&info)
                    );
                    eprintln!("{}", trusty_common::update::notice(&info));
                    if let Ok(mut guard) = update_available.lock() {
                        *guard = Some(info.latest);
                    }
                }
            });
        }

        // Issue #470 / #474: single-pass scan-only pin discovery — NO palace
        // opens. Run on the blocking pool because readdir is blocking I/O;
        // the scan is bounded (one level under each search root) so it
        // completes quickly. We populate `pin_project_map` on the shared
        // `AppState` arc so handlers can look up palace_id → project_path
        // cheaply.
        //
        // Fix #474: the completion log is emitted at `info!` level AND via
        // `eprintln!` to stderr directly. The `info!` is visible under
        // `RUST_LOG=info`; the `eprintln!` is visible regardless of the
        // tracing filter and matches the pattern used by `run_http_on` for
        // the bind-address announcement. This dual-emit guarantees the
        // operator can always confirm the scan ran, even when the daemon is
        // started via launchd (stderr → log file) or with the default
        // `RUST_LOG=warn` level.
        let pin_scan_started = std::time::Instant::now();
        let pin_map_ref = bg_state.pin_project_map.clone();
        // Fix #880: when a data-dir override is active the daemon is running
        // in an isolated environment (test rig, CI, parallel run). The
        // default_search_dirs() scan walks the REAL user environment
        // (~/Projects, ~/Developer, …) and would import palaces from the
        // live system into the isolated data root, defeating isolation.
        // Use an empty search list so the scan is a no-op; the pin map stays
        // empty for the lifetime of this isolated instance.
        let override_active = trusty_memory::is_data_dir_override_active();
        let scan_result = tokio::task::spawn_blocking(move || {
            let search_dirs = if override_active {
                Vec::new()
            } else {
                trusty_memory::startup_scan::default_search_dirs()
            };
            trusty_memory::startup_scan::scan_pin_map(&search_dirs)
        })
        .await;
        match scan_result {
            Ok(map) => {
                let count = map.len();
                let elapsed_ms = pin_scan_started.elapsed().as_millis() as u64;
                for (palace_id, project_path) in map {
                    pin_map_ref.insert(palace_id, project_path);
                }
                // Dual-emit: tracing INFO (visible under RUST_LOG=info) +
                // eprintln! to stderr (visible at any filter level, matching
                // the `run_http_on` bind-address announcement pattern).
                // Root cause of #474: when the daemon is started via
                // `trusty-memory start`, the child's stderr is redirected to
                // /dev/null and tracing output is silently lost; when started
                // via launchd the default RUST_LOG=warn suppresses info!.
                // eprintln! bypasses the tracing filter so the completion is
                // always visible in launchd logs and on the operator's
                // terminal when run in the foreground.
                tracing::info!(
                    pins_found = count,
                    elapsed_ms,
                    "startup pin scan complete: {count} pin(s) discovered in {elapsed_ms}ms"
                );
                eprintln!("startup pin scan complete: {count} pin(s) discovered in {elapsed_ms}ms");
            }
            Err(e) => {
                // spawn_blocking join error — should not happen in practice.
                tracing::warn!("startup pin scan task panicked or was cancelled: {e}");
                eprintln!("startup pin scan task panicked or was cancelled: {e}");
            }
        }
    });
}
/// Report the detected machine tier and budget at daemon startup (#6820).
///
/// Why: trusty-memory previously logged nothing about the host it was sizing
/// itself for, because it detected nothing — the palace cap was a fixed 64 on
/// every machine. An operator diagnosing memory pressure now sees the same tier
/// line trusty-search prints, from the same shared module, plus a one-line
/// advisory when the host is under the documented 16 GB minimum.
/// What: two `tracing` lines — the budget at `info`, and the sub-minimum
/// advisory at `warn` when `MachineBudget::minimum_advisory` returns one. Never
/// writes to stdout: this process speaks MCP JSON-RPC there.
/// Test: covered by `trusty_common::machine_tier::tests` for the values;
/// this function only formats them.
fn log_machine_budget(budget: &trusty_common::machine_tier::MachineBudget) {
    tracing::info!(
        "trusty-memory: detected {} MB RAM → tier={} \
         (daemon memory_limit_mb={}, index memory_limit_mb={})",
        budget.total_ram_mb,
        budget.tier,
        budget.memory_limit_mb,
        budget.index_memory_limit_mb,
    );
    if let Some(advisory) = budget.minimum_advisory() {
        tracing::warn!("trusty-memory: {advisory}");
    }
}

/// Report the palace root in use, and any palace it leaves out (#14581).
///
/// Why: the root depends on what lies in the data folder, and no other line
/// named it, so a short palace list could not be traced to its cause.
/// What: the root at `info`; the text of `palace_layout_problem` at `error`.
/// Test: the text by `trusty_common::palace_reserved::tests`; this only logs.
fn log_palace_root(root: &std::path::Path) {
    tracing::info!(root = %root.display(), "trusty-memory: palace root in use");
    if let Some(problem) = trusty_common::palace_reserved::palace_layout_problem(root) {
        tracing::error!("trusty-memory: {problem}");
    }
}
