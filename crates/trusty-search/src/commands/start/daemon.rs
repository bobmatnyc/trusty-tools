//! `handle_start` — the main entry point for `trusty-search start`.
//!
//! Why: the boot sequence is intricate (lockfile probe, embedder, app state,
//! background tasks) and benefits from being isolated from the adapter /
//! restore machinery.
//!
//! What: probes the lockfile fast-path, constructs `SearchAppState`, kicks off
//! embedder init on a background task, launches warm-boot, schema migrations,
//! auto-discovery, and finally hands off to `run_daemon`, which serves the
//! Unix socket only (#9214).
//!
//! Test: run `trusty-search start` twice in a row — the second invocation
//! must exit 1 with the "another daemon is already running" message. Run with
//! `--data-dir /tmp/ts-x` and confirm the lockfile lands there. Run with
//! `--no-auto-discover` and verify no "auto-discover" log lines appear.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use colored::Colorize;

use super::embedder::build_embedder;
use super::graceful_bootstrap::run_graceful_python_bootstrap;
use super::isolation::{StartPlan, DATA_DIR_ENV};
use super::restore::restore_indexes;
use crate::commands::prior_index_count::load_prior_index_count;

/// Refuse to start when a daemon is already live.
///
/// Why (#6590): this check used to run only inside the foreground daemon, and a
/// bare `trusty-search start` forks a detached `--foreground` child with
/// `Stdio::null()` before reaching it. The child raised the refusal and wrote it
/// to `/dev/null`, while the parent had already printed "Daemon starting in
/// background" and exited 0 - so an operator saw success against a daemon that
/// never started. The parent calls this BEFORE forking now.
/// What: `Ok(())` when `running_pid` is `None`, otherwise an error carrying
/// [`already_running_message`], whose text depends on the holder
/// ([`classify_lock_holder`], #10358). The foreground path calls it through
/// `standby::await_lock_or_refuse`, which stands by instead when launchd
/// supervises this process and the holder answers `search.health`. Takes the
/// pid rather than probing for it, so the refusal is testable without a live
/// daemon.
/// Test: `a_bare_start_refuses_before_forking_when_a_daemon_is_running`,
/// `a_start_proceeds_when_no_daemon_is_running`.
pub(super) fn refuse_if_already_running(running_pid: Option<u32>) -> Result<()> {
    let Some(pid) = running_pid else {
        return Ok(());
    };
    refuse_for_holder(pid, probe_lock_holder())
}

/// Build the refusal for a known live holder.
///
/// Why (#10358): split from the probe so the refusal text is testable for
/// either holder kind without touching the real lockfile or executable.
/// What: logs the refusal and returns the error `already_running_message`
/// renders for `holder`.
/// Test: `a_bare_start_refuses_before_forking_when_a_daemon_is_running`,
/// `a_healthy_peer_refusal_carries_no_kill_advice`.
pub(super) fn refuse_for_holder(pid: u32, holder: LockHolder) -> Result<()> {
    tracing::warn!("daemon already running (pid {pid}); refusing to start a second instance");
    #[cfg(target_os = "macos")]
    let supervised = crate::commands::service::launchd_agent_loaded();
    #[cfg(not(target_os = "macos"))]
    let supervised = false;
    Err(anyhow::anyhow!(already_running_message(
        pid,
        trusty_common::shutdown::termination_grace().as_secs(),
        supervised,
        holder
    )))
}

/// Evidence-based kind of the process holding the daemon lock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LockHolder {
    /// Started before the on-disk binary was last replaced: the OLD image.
    StaleImage,
    /// Anything else, including unknown: a live daemon doing its job.
    HealthyPeer,
}

/// Refusal text for a start that found another daemon holding the lock.
///
/// Why (#6590): naming the pid was not enough to act on. When `launchctl
/// bootout` cuts a snapshot flush short, `KeepAlive` respawns the OLD binary,
/// and every subsequent start refuses against that orphan; the remedy that
/// worked was a direct SIGTERM, bounded by nothing launchd controls.
/// What: a `HealthyPeer` gets one line with no kill advice (#10358). A
/// `StaleImage` gets the pid, the signal and the flush window; under launchd
/// the message stops there, because `KeepAlive` starts the replacement.
/// Test: `already_running_message_names_the_pid_and_the_signal`,
/// `already_running_message_defers_the_restart_to_launchd`,
/// `a_healthy_peer_refusal_carries_no_kill_advice`.
pub(super) fn already_running_message(
    pid: u32,
    grace_secs: u64,
    launchd_supervised: bool,
    holder: LockHolder,
) -> String {
    if holder == LockHolder::HealthyPeer {
        return format!("another instance (pid {pid}) is already serving; exiting");
    }
    let restart = if launchd_supervised {
        "launchd's KeepAlive then starts the replacement on its own.".to_string()
    } else {
        "Then re-run `trusty-search start`.".to_string()
    };
    format!(
        "Daemon already running (pid {pid}).\n\
         \n\
         This daemon predates the installed binary (it is the OLD image): a \
         truncated shutdown leaves launchd respawning it, and it keeps the lock.\n\
         \n\
         Remedy:  kill -TERM {pid}\n\
         Allow up to {grace_secs}s for its index-snapshot flush to finish — do not \
         SIGKILL it, that is what loses snapshots. {restart}\n\
         \n\
         Replacing the binary while the daemon is running causes macOS to SIGKILL \
         the process (Code Signature Invalid)."
    )
}

/// Decide whether the lock holder is the OLD image or a healthy peer.
///
/// Why (#10358): after a cold boot the holder is a peer launchd started a
/// moment earlier. Telling the operator to SIGTERM it sent them after a
/// healthy daemon, and the refusal fed the KeepAlive respawn loop.
/// What: the holder is `StaleImage` only when both times are known and the
/// binary on disk was modified after the holder started; everything else,
/// unknown included, is `HealthyPeer`.
/// Test: `lock_holder_is_stale_only_when_the_image_postdates_its_start`.
pub(super) fn classify_lock_holder(
    holder_started: Option<std::time::SystemTime>,
    image_modified: Option<std::time::SystemTime>,
) -> LockHolder {
    match (holder_started, image_modified) {
        (Some(started), Some(image)) if image > started => LockHolder::StaleImage,
        _ => LockHolder::HealthyPeer,
    }
}

/// Read the two timestamps `classify_lock_holder` needs.
///
/// Why: the holder rewrites the lockfile with its pid when it takes the lock,
/// so the file's mtime is its start time; the running binary's mtime is when
/// the image was last replaced. Both are one `stat`, with no process probe.
/// What: a failed `stat` yields `None`, which classifies as a healthy peer.
/// Test: `lock_holder_is_stale_only_when_the_image_postdates_its_start`
/// covers the decision; the stat itself is exercised by a live `start`.
pub(super) fn probe_lock_holder() -> LockHolder {
    let mtime = |p: &std::path::Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let started = crate::service::daemon_lock_path()
        .ok()
        .and_then(|p| mtime(&p));
    let image = std::env::current_exe().ok().and_then(|p| mtime(&p));
    classify_lock_holder(started, image)
}

/// Main entry point for `trusty-search start`.
///
/// Why: extracted from `main()`. The boot sequence is intricate (lockfile
/// probe, embedder, app state) and benefits from being its own unit.
/// What: probes the lockfile fast-path, then constructs `SearchAppState` and
/// hands off to `run_daemon`. Maps `DaemonError::AlreadyRunning` to a friendly
/// exit-1 message. When `data_dir` is `Some`, the override is stamped into
/// `TRUSTY_DATA_DIR` for the foreground path AND passed as an explicit
/// `--data-dir` CLI arg to the background self-spawn (issue #1182: the explicit
/// flag now always wins over any pre-existing `TRUSTY_DATA_DIR` in the
/// environment — #8149 made that true of the foreground path too). When
/// `no_auto_discover` is `true` (or `TRUSTY_NO_AUTO_DISCOVER=1` is set), the
/// post-hydration auto-discovery scan is skipped entirely so the daemon serves
/// only indexes already in `indexes.toml` or registered at runtime. Issue
/// #3929: the flag also gates warm-boot's colocated-root discovery scan
/// (`restore_indexes` → `collect_colocated_for_warmboot`) — previously that
/// scan ran unconditionally even with `--no-auto-discover` set, re-registering
/// already-tracked indexes under a second id and colliding on the shared
/// `.redb` corpus. #8176: an explicit data dir (`--data-dir` or
/// `TRUSTY_DATA_DIR`) also refuses the scan on every start, and
/// `auto_discover` is the explicit opt-in that grants it back; the decision is
/// taken once here (`StartPlan::resolve`) and forwarded to the background
/// child.
/// Test: run twice in a row — the second invocation must exit 1 with the
/// "another daemon is already running" message. Run with `--data-dir /tmp/ts-x`
/// and confirm the lockfile lands in `/tmp/ts-x/daemon.lock`. Unit coverage:
/// `spawn_args_include_data_dir_when_preset_env` in `tests/data_dir_forward.rs`;
/// `data_dir_flag_wins_over_an_inherited_env_value` and
/// `an_explicit_data_dir_never_auto_discovers_on_any_start` pin the two
/// resolvers; `handle_start_reads_the_plan_at_every_scan_site` pins the
/// wiring. #9214: the daemon serves its RPC socket only; #9536 removed the
/// ignored `--port`, `--no-http` and `TRUSTY_SEARCH_NO_HTTP`
/// (`removed_start_inputs_are_refused_or_unread`). `socket` names the RPC
/// socket the daemon binds instead of the data-dir one, and is forwarded to
/// the background child (`auto_start_binds_the_socket_the_client_resolved`).
pub async fn handle_start(args: super::StartArgs, verbose: bool) -> Result<()> {
    let super::StartArgs {
        foreground,
        device,
        data_dir,
        no_auto_discover,
        auto_discover,
        fanout_concurrency,
        serial,
        socket,
    } = args;
    // #9536: no retired-input warnings — clap rejects `--port` / `--no-http`.
    let device = device.as_str();
    let data_dir = data_dir.as_deref();
    // Apply the data-dir override as early as possible so every per-instance
    // path — the lockfile, `indexes.toml` and the RPC socket —
    // derives from it. #8149: an explicit `--data-dir` now wins over an
    // inherited `TRUSTY_DATA_DIR` on the foreground path too, matching the
    // background self-spawn's stated intent (#1182). Before this, a second
    // daemon that named its own data dir kept resolving the socket from the
    // FIRST daemon's value and bound it.
    // #8176: the scan decision rides on whether the data dir is explicit,
    // never on its contents — see `StartPlan`.
    let StartPlan {
        data_dir: resolved_data_dir,
        discovery,
    } = StartPlan::resolve(
        std::env::var_os(DATA_DIR_ENV),
        data_dir,
        no_auto_discover,
        auto_discover,
    )?;
    if let Some(dir) = resolved_data_dir.as_deref() {
        // Create the directory now so the child daemon can acquire its
        // lockfile immediately on first start.
        std::fs::create_dir_all(dir)
            .with_context(|| format!("create --data-dir directory: {}", dir.display()))?;
        // SAFETY: `set_var` is sound here because nothing else reads/writes
        // process env concurrently yet — this runs before the daemon starts
        // accepting requests (the tokio runtime and its worker threads already
        // exist at this point, since `handle_start` is itself async; the
        // soundness argument is "no concurrent env access", not "no workers").
        unsafe {
            std::env::set_var(DATA_DIR_ENV, dir);
        }
        tracing::info!("data-dir override: {}", dir.display());
    }
    // #12840: a non-production socket on the production data dir is refused
    // here, in the parent and the foreground path alike, before any lock is
    // taken or socket directory created.
    crate::service::start_socket_gate::check_start_socket(socket.as_deref())?;
    // #9214: an explicit socket gets its directory now, as `--data-dir` does:
    // created at 0700, or an existing one refused unless already 0700.
    if let Some(path) = socket.as_deref() {
        crate::service::socket::prepare_named_socket(path.to_path_buf())?;
    }

    if !discovery.runs_auto_discover() && !no_auto_discover {
        tracing::info!(
            "auto-discover: disabled for an explicit data dir (#8176); \
             pass --auto-discover to scan anyway"
        );
    }

    // #6590: refuse in the PARENT, before the fork below detaches the child's
    // stdio to /dev/null and discards everything it would have said.
    // #10358: only the forking parent. A `--foreground` start (launchd, systemd)
    // has no stdio to lose and reaches the standby gate below instead; running
    // this check for it would refuse before the gate could stand by.
    if !foreground {
        refuse_if_already_running(crate::service::running_daemon_pid())?;
    }
    // #9258: refuse a bad `[search]` config in the parent too, for the same
    // reason as above: the detached child's error would never be seen.
    crate::service::load_user_config()?;

    // Background self-spawn path: when invoked without `--foreground`, fork a
    // detached copy of ourselves with `--foreground` and return immediately.
    //
    // Why: prior to this, `run_daemon().await` blocked the current process
    // forever and held the controlling terminal. By detaching stdio to
    // `/dev/null` and returning, we let the caller (shell, make, tmux)
    // continue without owning the daemon's lifetime.
    //
    // launchd/systemd/Docker users (and `trusty-search service`) always pass
    // `--foreground` and stay on the inline path.
    // #11085: on Linux the detached start runs on the shared lifecycle: the
    // install-dir binary, and success only once its pid serves the socket.
    #[cfg(target_os = "linux")]
    if !foreground {
        let mut extra = vec!["--device".to_string(), device.to_string()];
        extra.extend(discovery.spawn_arg().map(str::to_string));
        if serial {
            extra.push("--serial".to_string());
        }
        if let Some(n) = fanout_concurrency {
            extra.extend(["--fanout-concurrency".to_string(), n.to_string()]);
        }
        if let Some(path) = socket.as_deref() {
            let path = path.to_str().context("--socket must be UTF-8")?;
            extra.extend(["--socket".to_string(), path.to_string()]);
        }
        return crate::commands::linux_lifecycle::start(data_dir, socket.as_deref(), extra).await;
    }
    if !foreground {
        // Validate `--device` here too so a typo doesn't silently spawn a
        // child that will then immediately exit non-zero.
        match device {
            "auto" | "cpu" | "gpu" => {}
            other => {
                anyhow::bail!("invalid --device value '{other}'; expected one of: auto, cpu, gpu")
            }
        }
        let exe = std::env::current_exe()
            .map_err(|e| anyhow::anyhow!("could not resolve current_exe: {e}"))?;
        let mut cmd = std::process::Command::new(&exe);
        // #9214: no `--port` — the child binds no TCP port.
        cmd.arg("start")
            .arg("--foreground")
            .arg("--device")
            .arg(device);
        // #8176: forward the DECISION, not the flag — see
        // `spawn_auto_discover_arg`.
        if let Some(flag) = discovery.spawn_arg() {
            cmd.arg(flag);
        }
        // Issue #2845: forward the fan-out bounding flags to the foreground
        // child so the detached daemon honours them (mirrors --device).
        if serial {
            cmd.arg("--serial");
        }
        if let Some(n) = fanout_concurrency {
            cmd.arg("--fanout-concurrency").arg(n.to_string());
        }
        // #9214: the detached child binds the socket this invocation named.
        if let Some(path) = socket.as_deref() {
            cmd.arg("--socket").arg(path);
        }
        // Issue #1182: pass --data-dir explicitly so the CLI flag wins even
        // when TRUSTY_DATA_DIR was already set in the parent environment.
        // Relying solely on env inheritance loses the explicit flag when the
        // parent's TRUSTY_DATA_DIR differs from the requested --data-dir.
        if let Some(dir) = data_dir {
            cmd.arg("--data-dir").arg(dir);
        }
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        // #8783: own session, so a group kill aimed at this CLI's caller spares
        // the daemon. Not `spawn_current_exe`: `--data-dir` may be non-UTF-8.
        trusty_common::daemon_guard::start_in_new_session(&mut cmd);
        let child = cmd
            .spawn()
            .map_err(|e| anyhow::anyhow!("could not spawn detached daemon: {e}"))?;
        let pid = child.id();
        eprintln!(
            "{} Daemon starting in background (pid {pid}). Run `trusty-search status` to verify readiness.",
            "✓".green()
        );
        return Ok(());
    }

    // #8900: opt-in parent-death linkage, armed before anything can block. A
    // test stamps its spawn with `parent_death::exit_with_parent`; SIGKILL that
    // test and no `Drop` runs, so without this watchdog the daemon outlives the
    // run. Absent `TRUSTY_EXIT_WITH_PARENT` (launchd, a hand run) it arms nothing.
    trusty_common::parent_death::arm_from_env("trusty-search");

    // Issue #35: the foreground daemon owns tracing init so it can wire the
    // in-memory `LogBuffer` that backs `GET /logs/tail`.
    let (log_buffer, _error_store) = trusty_common::init_tracing_with_buffer_and_capture(
        if verbose { 2 } else { 0 },
        trusty_common::log_buffer::DEFAULT_LOG_CAPACITY,
        "trusty-search",
        env!("CARGO_PKG_VERSION"),
    );

    // #10358: decided here, BEFORE `save_daemon_env` below. A refused manual
    // `start --foreground` used to reach that write and replace the live
    // holder's `daemon.env` with the caller's memory-limit variables, which the
    // next launchd restart then inherited.
    // Fast-path: bail before loading the 86 MB embedding model when
    // another daemon is already running.
    //
    // Issue #87 (Option A): if the lockfile exists and the recorded PID is
    // *alive*, print an actionable warning and exit 1.
    // #6590: the bare `start` parent already ran this before forking; the
    // foreground path reaches it here, which is what launchd and systemd take.
    // #10358: under launchd, a healthy holder means stand by (before any heavy
    // init) instead of exiting 1 into a 30 s KeepAlive respawn loop.
    if super::standby::await_lock_or_refuse(socket.as_deref()).await?
        == super::standby::LockWait::Terminated
    {
        return Ok(());
    }

    // Translate the `--device` CLI flag into the `TRUSTY_DEVICE` env var.
    //
    // SAFETY: invoked on the main thread before tokio spawns any workers.
    if std::env::var_os("TRUSTY_DEVICE").is_none() {
        match device {
            "cpu" | "gpu" => unsafe {
                std::env::set_var("TRUSTY_DEVICE", device);
            },
            "auto" => {}
            other => {
                anyhow::bail!("invalid --device value '{other}'; expected one of: auto, cpu, gpu")
            }
        }
    }

    // Issue #2845: translate the fan-out bounding flags into the
    // `TRUSTY_SEARCH_FANOUT_CONCURRENCY` env var the daemon reads per request.
    // `--serial` == concurrency 1 and wins over `--fanout-concurrency`.
    // An explicit env var set in the shell always wins (matches --device).
    //
    // SAFETY: `set_var` is sound here because nothing else reads/writes
    // process env concurrently yet — this runs before the daemon starts
    // accepting requests (the tokio runtime and its worker threads already
    // exist at this point, since `handle_start` is itself async; the
    // soundness argument is "no concurrent env access", not "no workers").
    if std::env::var_os("TRUSTY_SEARCH_FANOUT_CONCURRENCY").is_none() {
        let resolved = if serial {
            Some(1_usize)
        } else {
            fanout_concurrency.map(|n| n.max(1))
        };
        if let Some(n) = resolved {
            unsafe {
                std::env::set_var("TRUSTY_SEARCH_FANOUT_CONCURRENCY", n.to_string());
            }
            tracing::info!("fan-out concurrency cap set to {n} (serial={serial})");
        }
    }

    // Persist any memory-limit env vars set in the current shell so that
    // launchd restarts pick them up via `daemon.env`.
    crate::service::save_daemon_env();

    // Source daemon.env into the current environment (env var > file > default).
    crate::service::load_daemon_env();

    // Issue #747 Fix D: warn on stale TRUSTY_DEVICE=cpu (Apple Silicon).
    crate::commands::startup_checks::warn_if_stale_cpu_device_on_apple_silicon();

    // Auto-tune memory caps based on detected system RAM (issue: memory-tier
    // autosizing).
    //
    // SAFETY: invoked before tokio spawns any indexing workers.
    let policy = crate::core::MemoryPolicy::detect();

    // #6820: below the 16 GB minimum the daemon now DEGRADES instead of exiting.
    // It used to `bail!` here, so a 12 GB host got no search at all rather than a
    // smaller one. See `ram_minimum_advisory` for the posture and the retained
    // TRUSTY_SKIP_RAM_CHECK escape hatch.
    if let Some(advisory) = ram_minimum_advisory(policy.total_ram_mb) {
        tracing::warn!("{advisory}");
        eprintln!("trusty-search: {advisory}");
    }

    policy.log_summary();
    // #6821: the resident-index cap now defaults to a tier-scaled number, so
    // say which number is in force and where it came from.
    crate::service::lazy_loader::log_resident_index_cap(policy.tier);
    let _ = foreground;

    // #8270: under launchd fd 2 is `StandardErrorPath`, opened once; reopen it
    // after newsyslog renames it. This spawns a task, so it sits below every
    // `set_var` above. No-op for a tty, pipe or `/dev/null` stderr (the
    // detached child above).
    #[cfg(unix)]
    if let Some(log) = crate::service::log_reopen::arm_for_current_stderr() {
        tracing::debug!("stderr log {} is reopened after a rotation", log.display());
    }

    // Issue #81: detect orphan daemons whose PIDs are NOT recorded in the
    // lockfile. Reap them now so we don't end up with two daemons fighting
    // over the lock and the socket.
    //
    // #4395: this used to SIGTERM every process on the machine named
    // `trusty-search` with `start` in argv and SIGKILL the survivors 3 s later,
    // so a `start` in an isolated data dir destroyed the healthy production
    // daemon. It now reaps only processes positively identified as sharing our
    // own data directory, and allows them the same termination window every
    // other path grants (#4393). See `reap_orphans`'s module doc for why the
    // data directory is the identity signal and process name never was.
    super::reap_orphans::reap_orphans_before_start();

    // Construct `SearchAppState` immediately; kick off model loading on
    // a background task, and let `run_daemon` bind the socket right away.
    // Handlers that need the embedder return `503 Service Unavailable` until
    // `state.install_embedder()` flips the watch channel.
    // #9258: a bad `[search]` section stops startup; see `load_user_config`.
    let cfg = crate::service::load_user_config()?;

    let metrics_state = match crate::service::metrics::install_recorder() {
        Ok(state) => Some(state),
        Err(e) => {
            tracing::warn!("could not install prometheus recorder: {e} (metrics disabled)");
            None
        }
    };

    let mut state =
        crate::service::SearchAppState::new(crate::core::registry::IndexRegistry::new())
            .with_local_model(cfg.local_model)
            .with_openrouter_model(cfg.openrouter_model)
            .with_openrouter_api_key(cfg.openrouter_api_key)
            .with_lexical_defaults(cfg.lexical_defaults)
            .with_log_buffer(log_buffer);
    if let Some(m) = metrics_state {
        state = state.with_metrics(m);
    }

    // Issue #110 Phase 2: the embedder init runs on a dedicated background
    // task so the socket can bind and accept requests while the ONNX
    // model (or trusty-embedderd subprocess) is coming up.
    let init_timeout_secs: u64 = std::env::var("TRUSTY_EMBEDDER_INIT_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(60);

    let install_state = state.clone();
    tokio::spawn(async move {
        let runtime_handle = tokio::runtime::Handle::current();

        let init_handle = tokio::task::spawn_blocking(move || {
            // `build_embedder` is async; using `block_on` here is correct
            // because we're on a `spawn_blocking` thread (not a Tokio worker).
            runtime_handle.block_on(build_embedder())
        });

        let init_result =
            tokio::time::timeout(Duration::from_secs(init_timeout_secs), init_handle).await;

        match init_result {
            Ok(Ok(Ok((embedder, pid_slot, switchable, needs_graceful_bootstrap)))) => {
                // Issue #282: if the sidecar path returned a PID slot, install
                // it on the state so `/health` and the reindex RSS poller can
                // read the child PID lock-free.
                if let Some(slot) = pid_slot {
                    install_state.install_embedderd_pid_slot(slot).await;
                }
                // Epic #3524 slice 6 (PR 2/5 ordering fix): stash the concrete
                // SwitchableEmbedder handle BEFORE flipping embedder
                // readiness, so a reader can never observe
                // `is_embedder_ready() == true` while
                // `current_switchable_embedder()` is still `None` — closes
                // the gap PR-1 left open (`/health` handles a `None` read
                // gracefully regardless, but there is no reason to leave the
                // gap open when installing in the other order removes it
                // entirely). A later slice's hot-swap orchestrator and
                // `/health` both reach `swap_to`/`active()` through this
                // handle without downcasting the trait object.
                install_state.install_switchable_embedder(Arc::clone(&switchable));
                install_state.install_embedder(Arc::clone(&embedder)).await;
                // Epic #3524 slice 6 (PR 5/5 — the default flip): the
                // graceful Apple-Silicon default arm serves on ort above and
                // needs the python/MPS bootstrap to run in the background —
                // spawn it now, right after both the switchable handle and
                // the embedder slot are visible, so the orchestrator's
                // eventual `swap_to` / `install_embedderd_pid_slot` calls
                // race no in-progress install. Detached: never blocks the
                // socket listener or the rest of this init task. No-op (never
                // spawned) unless the platform is Apple Silicon (aarch64
                // macOS) and the user did not force `TRUSTY_EMBEDDER=stdio`
                // — see `resolve_default_embedder_mode_for`.
                if needs_graceful_bootstrap {
                    // #9949: the task can now outlive startup (background
                    // retries), so shutdown needs its handle to stop it.
                    let control_owner = Arc::clone(&switchable);
                    let task = tokio::spawn(run_graceful_python_bootstrap(
                        switchable,
                        install_state.clone(),
                    ));
                    control_owner.bootstrap_control().attach_task(task);
                }
                // Issue #41: worker pool — priority-aware dispatch, bounded queue.
                let tracker = Arc::clone(&install_state.embedder_stall_tracker);
                use crate::service::embed_pool::EmbedPool;
                let base = EmbedPool::with_autotune(Arc::clone(&embedder));
                let pool = std::sync::Arc::new(base.with_stall_tracker(tracker));
                install_state.install_embed_pool(pool).await;
                tracing::info!("embedder ready — vector lane online");
                let prior = load_prior_index_count(); // Issue #873: FDA regression baseline.
                install_state
                    .prior_index_count
                    .store(prior, std::sync::atomic::Ordering::Relaxed);
                // #767: before the first allowlist-gated restore, carry the
                // roots this daemon is ALREADY serving into `allowlist.toml`.
                // Without this, switching on default-deny would silently stop
                // indexing a working install.
                // #5926: runs once per install, keyed on the `.grandfathered`
                // stamp rather than on whether `allowlist.toml` exists — a
                // pre-upgrade file the gate never read is incomplete, not
                // curated. Once the stamp is written, a pruned root stays
                // pruned.
                if let Ok(registry_path) = crate::service::persistence::indexes_toml_path() {
                    if let Err(e) = crate::allowlist::grandfather_existing_indexes(
                        &install_state.allowlist_paths,
                        &registry_path,
                    ) {
                        tracing::warn!(
                            "allowlist: first-run grandfather pass failed: {e:#} — \
                             already-registered roots may now be refused; \
                             approve them with `trusty-search index add` (#767)"
                        );
                    }
                }
                // Issue #85: restore every index recorded in `indexes.toml`.
                // Issue #3929: `no_auto_discover` must also gate the warm-boot
                // colocated-root discovery scan, not just `auto_discover_and_index`
                // below — see `restore_indexes`'s doc comment.
                restore_indexes(
                    &install_state,
                    &embedder,
                    discovery.warm_boot_skips_colocated(),
                )
                .await;
                // Issue #1670: boot-time stale-index reconciliation — for each
                // restored index, compare the stored indexed_head_sha against
                // the current git HEAD and reindex only what changed (or fall
                // back to a full background reindex if the delta is too large).
                // Gated by TRUSTY_NO_BOOT_RECONCILE=1.
                crate::service::reconcile::reconcile_stale_indexes(&install_state).await;
                crate::core::migration::spawn_index_migrations(&install_state);
                // #10664 D3b: automatic embedder rebuilds start only after warm boot.
                crate::service::auto_rebuild::spawn_worker(install_state.clone());
                // #8085, #8958: re-open transiently quarantined corpora in process.
                crate::service::corpus_reopen::spawn_corpus_reopen_sweep(install_state.clone());
                // Issue #41 Phase 1: prime the `trusty_index_count` gauge.
                crate::service::metrics::set_index_count(install_state.registry.list().len());
                // Issue #40: auto-discover Claude Code / git projects.
                // Issue #314: skip when `--no-auto-discover` / `TRUSTY_NO_AUTO_DISCOVER=1`.
                // #8176: `discovery` already folded in the explicit-data-dir
                // default and the `--auto-discover` opt-in.
                if discovery.runs_auto_discover() {
                    tokio::spawn(crate::commands::discover::auto_discover_and_index());
                } else if let Some(reason) = discovery.skip_reason() {
                    tracing::info!("{reason}");
                }
            }
            Ok(Ok(Err(e))) => {
                let msg = format!("embedder init failed: {e}");
                install_state.install_embedder_error(msg.clone()).await;
                eprintln!(
                    "{} embedder failed to initialize: {e}\n\
                     Daemon is up but running BM25-only. Check the model cache at \
                     ~/Library/Caches/trusty-search/models/ and network access.",
                    "✗".red()
                );
            }
            Ok(Err(join_err)) => {
                let msg = format!("embedder init task panicked: {join_err}");
                install_state.install_embedder_error(msg).await;
            }
            Err(_elapsed) => {
                // Timeout fired. The blocking init thread is intentionally
                // leaked — we cannot safely cancel native ORT code.
                tracing::error!(
                    "embedder init timed out after {init_timeout_secs}s — \
                     ONNX session did not start (try \
                     TRUSTY_EMBEDDER_INIT_TIMEOUT_SECS=120 or check ORT \
                     compatibility, see GitHub #121)"
                );
                let msg = format!("init timed out after {init_timeout_secs}s");
                install_state.install_embedder_error(msg).await;
                eprintln!(
                    "{} embedder init timed out after {init_timeout_secs}s — \
                     see GitHub #121. Daemon is up in BM25-only mode.",
                    "✗".red()
                );
            }
        }
    });

    // Issue #537: throttled startup update check. Runs once per 24h (on-disk
    // cache). Non-blocking: failure degrades to "no update info".
    {
        let update_available = state.update_available.clone();
        tokio::spawn(async move {
            let crate_name = env!("CARGO_PKG_NAME");
            let current = env!("CARGO_PKG_VERSION");
            if let Some(info) = trusty_common::update::check_throttled(crate_name, current).await {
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

    // The auto-spawned trusty-embedderd subprocess needs no explicit shutdown
    // hook: on the ordinary `run_daemon` `Err`/`bail!` paths below the
    // supervisor task's `kill_on_drop(true)` Child reaps it when dropped.
    // Issue #1746: the graceful-exit path below this match instead calls
    // `std::process::exit(0)`, which bypasses `Drop` (and `kill_on_drop`)
    // entirely — on that path the sidecar is reaped by the stdin-EOF path in
    // `trusty-embedderd`'s own stdio loop (`stdio_server::run_stdio_server`,
    // `crates/trusty-embedderd/src/stdio_server.rs:57-60`): when this process
    // dies, the OS closes its end of the sidecar's stdin pipe, `read_line`
    // returns `Ok(0)`, and the sidecar exits cleanly on its own.
    // #9214: the socket is the daemon's only listener.
    match crate::service::run_daemon(state, socket).await {
        Ok(()) => {}
        Err(crate::service::DaemonError::AlreadyRunning(p)) => {
            // Issue #126: a `start` that loses the lock race AFTER the early
            // standby gate (the holder took it in between) is a duplicate.
            //
            // #10358: the exit code does not select a restart policy.
            // `KeepAlive` is `Always` (#4113), so launchd relaunches after
            // `ThrottleInterval` either way, and the early gate then stands by
            // behind the now-serving holder. Logged at info: this exit used to
            // be invisible at debug while launchd respawned it 751 times.
            tracing::info!(
                "daemon already running (lock at {}), exiting to avoid a second instance",
                p.display()
            );
            std::process::exit(1);
        }
        Err(e) => anyhow::bail!("daemon failed: {e}"),
    }
    // Issue #1746: by the time `run_daemon` returns `Ok`, the graceful drain,
    // best-effort per-index flush, and PID-lockfile release have all completed.
    // #9459: so has the bounded corpus close, since `exit(0)` runs no redb `Drop`.
    // Exit the process immediately instead of returning up through `main` and
    // dropping the tokio runtime: a worker left stuck in a blocking HNSW
    // `Index::save` FFI call, or a CUDA/embedder teardown that deadlocks at
    // exit, would otherwise wedge runtime teardown until systemd's
    // `TimeoutStopSec` (300 s) fired a SIGKILL. See the comment above this
    // match for how the embedder sidecar is still reaped on this path despite
    // `exit(0)` bypassing `Drop`.
    std::process::exit(0)
}

/// The startup advisory a sub-16 GB host earns, or `None` at or above the
/// minimum.
///
/// Why (#6820): this used to be an `anyhow::bail!` in `run_daemon_inner` — a
/// 12 GB laptop got no search at all rather than a smaller one. The suite's bar
/// is now "24 GB supported, 16 GB minimum, documented degrade below", so the
/// daemon warns once and keeps serving on the reduced
/// `trusty_common::machine_tier::MemoryTier::Degraded` caps. Returning an
/// `Option<String>` rather than a `Result` is what makes the no-abort contract
/// visible in the signature and testable without booting a daemon.
/// What: delegates the wording to `MachineBudget::minimum_advisory` so
/// trusty-search and trusty-memory say the same thing. `TRUSTY_SKIP_RAM_CHECK=1`
/// still suppresses it — the flag used to bypass the exit and now silences the
/// advisory, for an operator who has already accepted the trade.
/// Test: `degraded_host_earns_an_advisory_and_does_not_error`,
/// `supported_host_earns_no_advisory`, `skip_ram_check_suppresses_the_advisory`.
fn ram_minimum_advisory(total_ram_mb: u64) -> Option<String> {
    if std::env::var("TRUSTY_SKIP_RAM_CHECK").as_deref() == Ok("1") {
        return None;
    }
    trusty_common::machine_tier::MachineBudget::from_total_ram_mb(total_ram_mb).minimum_advisory()
}

#[cfg(test)]
mod ram_minimum_tests {
    use super::ram_minimum_advisory;

    /// The #6820 regression test: a 12 GB host produces an advisory MESSAGE, and
    /// there is no error path to produce at all. Before this the same input
    /// reached `anyhow::bail!` and the daemon exited before binding.
    #[test]
    fn degraded_host_earns_an_advisory_and_does_not_error() {
        let msg = ram_minimum_advisory(12 * 1024).expect("12 GB is below the minimum");
        assert!(msg.contains("12288 MB"), "{msg}");
        assert!(msg.contains("16 GB minimum"), "{msg}");
        assert!(msg.contains("Degraded"), "{msg}");
    }

    #[test]
    fn supported_host_earns_no_advisory() {
        for mb in [16 * 1024, 24 * 1024, 128 * 1024] {
            assert_eq!(ram_minimum_advisory(mb), None, "{mb} MB is supported");
        }
    }

    /// `TRUSTY_SKIP_RAM_CHECK=1` keeps working: it silences the advisory now that
    /// there is no exit left for it to bypass.
    #[test]
    #[serial_test::serial]
    fn skip_ram_check_suppresses_the_advisory() {
        let prior = std::env::var("TRUSTY_SKIP_RAM_CHECK").ok();
        // SAFETY: serialized against every other env-mutating test in this
        // binary by `#[serial_test::serial]`.
        unsafe { std::env::set_var("TRUSTY_SKIP_RAM_CHECK", "1") };
        let suppressed = ram_minimum_advisory(12 * 1024);
        unsafe {
            match prior {
                Some(v) => std::env::set_var("TRUSTY_SKIP_RAM_CHECK", v),
                None => std::env::remove_var("TRUSTY_SKIP_RAM_CHECK"),
            }
        }
        assert_eq!(suppressed, None);
    }
}
