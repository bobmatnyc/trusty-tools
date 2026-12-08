# Changelog

All notable changes are documented in this file.

Format follows [Keep a Changelog](https://keepachangelog.com/en/1.0.0/).

---

## [0.3.0] — 2026-12-05

### Fixed

- The Python sidecar clamps its MPS encode batch to 128 (was 512), so one encode stays under the supervisor's 4096 MB footprint ceiling. Measured peak footprint at 512 texts x 256 tokens: 8126 MB at batch 512, 2431 MB at 128, with no throughput loss (#12387).
- `ensure_venv` and `ensure_venv_eager` now make the materialized sidecar `project/` equal the Python sources embedded in the running binary before they return ready. Before, `project/` was written only when the venv was first built, so a source change under an unchanged `uv.lock` (such as the #12387 batch clamp) never reached an install with a ready venv. The refresh swaps in a complete new tree under the bootstrap lock, does not rebuild the venv, and fails the call when it cannot write (#12923).

### Changed

- Rebuilt against trusty-common 0.71 (was 0.67). `uv_fetch::pinned_digest` and `UvError` carry trusty-common 0.71 integrity types, so a caller must use trusty-common 0.71 too.

## [0.2.3] — 2026-11-08

### Security

- Bump the sidecar `torch` pin to `>=2.10.0,<2.11` (resolves 2.10.0) to fix GHSA-63cw-57p8-fm3p / CVE-2026-24747, remote code execution via untrusted checkpoint files (Dependabot #413, #414)

## [0.2.2] — 2026-11-07

### Added

- Success frames carry an optional `result.window`, the model's `max_seq_length`, omitted when unknown (#9284).

### Fixed

- `trusty-embedderd-py --version` and `-V` print the version and exit 0 without bootstrapping the venv; they no longer create a lock or project dir (#10582).

## [0.2.0] — 2026-10-21

### Breaking

- trusty-embedderd-py 0.2.0 is library-only: it no longer builds or installs the `trusty-embedderd-py` launcher binary. trusty-search now ships that binary, so `cargo install trusty-search` installs it next to `trusty-search` (#9468).
- If you installed the launcher on its own (`cargo install trusty-embedderd-py`), uninstall it with `cargo uninstall trusty-embedderd-py` before you upgrade trusty-search; cargo refuses to install a binary that another package owns. `tctl` takes over the launcher with `cargo install --force` from the release that ships this change and never runs `cargo uninstall` (#9468).
- New `trusty_embedderd_py::run()` holds the launcher logic the old `main` had; its CLI, arguments and exit codes are unchanged (#9468).

### Added

- The venv bootstrap now uses a cached, verified `uv` when none is installed: an installed `uv` (`TRUSTY_UV_BIN`, `PATH`, the well-known install dirs) still wins, and otherwise `<data>/py-embedder/uv/0.12.23/uv` is used only when its bytes match the digest recorded at install. The new `uv_fetch::install_verified` checks an on-disk uv 0.12.23 archive against an embedded SHA-256 before extracting it and refuses unsafe entries; under its `.fetch.lock` it first removes any `.uv.tmp.*` file a killed install left, and stops with an error if one cannot be removed (#9468).
- The venv bootstrap now fetches the pinned uv 0.12.23 over HTTPS when no `uv` is installed or cached, so a machine without uv can bootstrap the Python/MPS sidecar. The archive is checked against the SHA-256 embedded in the binary before anything is extracted, and the download is bounded to 300 s in total and 64 MiB; a slow or oversized download fails instead of hanging. Racing bootstraps download once: each re-checks the cache after taking `.fetch.lock` (#9966).
- `TRUSTY_UV_FETCH=0` (or `false`, `off`, `no`) turns the download off. With no uv found the bootstrap then fails with an error that names `TRUSTY_UV_FETCH` and `TRUSTY_UV_BIN`, replacing the earlier "not yet available" message, and trusty-search stays on the Rust ort embedder (#9966).
- A cached uv that fails its digest check (a changed binary or a torn `uv.sha256`) is never run: with the download on it is replaced by a freshly verified download, and with `TRUSTY_UV_FETCH=0` the bootstrap fails and names the refused file. `install_verified` now refuses an archive over 64 MiB before reading it (#9966).
- `locate_uv`, and with it `trusty-search doctor` without `--fix`, never fetches: it finds only an installed or verified cached uv and writes nothing. With neither, the doctor's uv row is a warning that uv is not installed and that the bootstrap fetches the pinned uv 0.12.23 unless `TRUSTY_UV_FETCH=0`; with `TRUSTY_UV_FETCH=0` it stays an error. The venv build and `doctor --fix` still fetch (#9966).
- Venv-build failures are typed: `VenvBuildError` (`InsufficientDisk`, `Timeout`, `DownloadFailed`, `StepFailed`) and `failure_kind`, which reads an error's first typed cause and answers `Transient` or `Permanent`. A network failure or timeout (a stalled or failed `uv python install` / `uv pip sync`, a failed uv download, a stalled first smoke test, or a network failure while the smoke test downloads the model, which it reports with exit code 75) is transient; low disk, `ENOSPC`, `TRUSTY_UV_FETCH=0` with no uv, a failed local uv step and untyped errors are permanent. A download step, the model download included, that fails with less than ~3 GB free reports `InsufficientDisk`. A build that follows a failed one first removes the unfinished venv, so `uv venv` does not refuse the leftover directory; a venv marked `.ready` is never removed (#9971).

### Fixed

- The Python embed sidecar calls `torch.mps.empty_cache()` after every encode on MPS (never on CPU or CUDA), so the MPS allocator no longer keeps the memory of every batch shape it has seen. A missing `torch.mps` is skipped and a failing call is logged once (#9828).

## [0.1.5] — 2026-09-28

### Fixed

- `run_bounded_python_check` no longer reports a venv recheck as `Failed`
  when the spawn itself is starved by CI contention (EAGAIN/ENOMEM) — the
  check budget now covers the spawn attempt, and a transient spawn error
  retries within it instead of returning a false-negative failure (#5328).
- A venv recheck no longer reports `Failed` when Linux refuses to exec the interpreter with ETXTBSY ("Text file busy") because another process briefly holds it open for writing; the spawn retries within its budget like EAGAIN/ENOMEM (#5328).

### Documentation

- Repaired every broken rustdoc intra-doc link in this crate and added
  `#![deny(rustdoc::broken_intra_doc_links)]` to its crate root(s), so a new
  one fails the build instead of shipping as dead text on docs.rs (#5744).

## [0.1.2] — 2026-08-04

### Fixed

- A `.ready` venv recheck that runs out of time is no longer treated as proof
  the venv is broken. The eager, once-per-daemon-start `import
  sentence_transformers` recheck ran under a flat 10 s budget while the daemon
  warm-booted hundreds of indexes, so torch's import routinely exceeded it and
  an intact venv was condemned to a full rebuild. A timeout is now a distinct
  outcome (retried once with a much larger budget, then reported as
  indeterminate and the venv reused) rather than a verification failure (#4125)
- `uv` discovery no longer looks only at the live `PATH`. `uv` lives in
  `/opt/homebrew/bin`, which launchd's minimal daemon `PATH` omits, so every
  needless rebuild hard-failed with "`uv` not found on PATH" and pinned
  trusty-search on the Rust ort embedder for the rest of the daemon's lifetime.
  Discovery now goes through `trusty_common::bin_resolve::resolve_binary`, the
  shared resolver added for the same bug class in #1298 (#4125)

### Changed

- Internal only, no behaviour change: the `.ready` full-import recheck's
  retry policy and the venv-layout derivation are now separate, injectable
  seams (`recheck_with_one_retry`, `resolve_layout_in`). This lets their tests
  assert ordering and budgets directly instead of racing a sleeping subprocess
  against a wall-clock budget, and removes the process-global
  `TRUSTY_DATA_DIR_OVERRIDE` mutation from most of them entirely (#4125)

## [0.1.1] — 2026-07-21

Patch release closing unpublished source drift under the already-published
0.1.0 (issue #3366 defect class): the epic #3524 slice 5 device-echo change
below landed on `main` after 0.1.0 was published to crates.io without a
version bump, so the live 0.1.0 tarball (this crate embeds its Python
payload via `include_dir!` at publish time) does not contain it. Published
now as the direct dependency of trusty-search 0.38.0's slice 6 default flip,
whose live `/health` provider readback relies on this field.

### Added

- **Response frames echo the actual resolved torch device** (epic #3524
  slice 5, issue #3493 P1) — `build_encoder` now attaches the resolved device
  (`"mps"` / `"cuda"` / `"cpu"`) to the returned encoder callable as a
  `.device` attribute, and `protocol.handle_frame` echoes it as an optional
  `result.device` field on every success frame when the encoder sets one.
  Lets `trusty-search`'s `/health` report the real device instead of a
  build-features prediction. Omitted entirely when the encoder has no
  `.device` attribute, so the wire shape is unchanged for any torch-free
  stub encoder (e.g. the protocol conformance tests).

## [0.1.0] — 2026-07-20

Initial release — opt-in Python/MPS embedding sidecar launcher for
trusty-search (epic #3524, slices 2-4). **DEFAULT-OFF**: only active when
`TRUSTY_EMBEDDER=python` selects it. Refs #3524, #3498, #3493.

### Fixed

- **HIGH: SIGTERM could hang the sidecar, needing SIGKILL.** The previous
  `SIGTERM` handler called `sys.stdin.close()` from inside the handler while
  the main thread was blocked in `sidecar.serve`'s `for line in stdin:` read —
  a reentrant call into the same (non-reentrant) `BufferedReader`, which raised
  a `RuntimeError` *inside the handler* that was swallowed by a bare
  `except Exception`, leaving the read (and process) hung forever. The handler
  now raises a dedicated `_ShutdownRequested` exception instead of touching
  stdin; per PEP 475 this propagates cleanly out of the interrupted blocking
  read, and `serve()`'s existing `finally` (drain the queue, join the worker)
  still runs during the unwind. Added a real-signal regression test
  (`test_signal_shutdown.py`) that spawns the sidecar as a subprocess with
  stdin held open and asserts a real `SIGTERM` produces a prompt, clean exit —
  the prior conformance suite only covered EOF via an in-memory `StringIO`,
  never a real signal.

### Added

- **Progress-aware shutdown watchdog.** `sidecar.py`'s shutdown path no longer
  bounds the worker-join with a flat timeout (which would force-exit a
  legitimately slow-but-healthy drain — e.g. a reindex burst queued right at
  SIGTERM — dropping in-flight, not hung, replies). The worker now marks a
  monotonic `_ProgressTracker` timestamp after each completed item;
  `_join_with_progress_watchdog` polls in short (1s) increments and only
  force-exits (`os._exit(1)`) once NO item has completed for 20s — a genuine
  wedge (e.g. a hung MPS `encode()` mid-batch), not merely a long drain. New
  tests (`test_shutdown_watchdog.py`) cover both: a slow-but-progressing
  worker drains fully without force-exit, and a truly wedged worker
  force-exits within the no-progress window.
- **`TOKENIZERS_PARALLELISM=false` by default.** Set (via `setdefault`, so an
  operator override is never clobbered) before `sentence_transformers`/
  `transformers` are ever imported, eliminating the extra
  `multiprocessing.resource_tracker` child HuggingFace tokenizers otherwise
  spawns and the associated "leaked semaphore" shutdown noise — a simpler
  process tree with one fewer orphan-prone child.
- **Two-tier `.ready` sentinel re-verification.** `.ready` is no longer
  trusted forever (a post-build corruption — a broken native `.so`, an ABI
  shift, a half-deleted directory — would otherwise route real traffic to a
  broken interpreter), but the recheck depth now depends on the caller:
  `ensure_venv()` — called by the `trusty-embedderd-py` launcher binary on
  EVERY respawn — uses the CHEAP, torch-free `verify_venv_alive` (interpreter
  liveness + an installed-package marker-file check, bounded to 5s, no
  `import sentence_transformers`) so a respawn never re-pays torch's import
  cost and undercuts the point of a longer idle-shutdown window.
  `ensure_venv_eager()` — called ONCE by trusty-search's daemon at `start` —
  uses the FULL `verify_full_import_smoke` (a real `import
  sentence_transformers`, bounded to 10s), since that cost is paid only once
  per daemon lifetime. A venv that fails its recheck is rebuilt instead of
  silently serving from a broken interpreter; if the rebuild itself fails, the
  error propagates so `commands/start/embedder.rs`'s existing
  fall-back-to-ort path fires.

- **Python sidecar module `trusty_embed_sidecar`** (slice 2): a hardened,
  production stdio JSON-RPC 2.0 server speaking the EXACT
  `trusty-embedderd` wire protocol (`embed` method, newline-framed, id echoed
  verbatim, stdout = frames only / logs to stderr, empty-batch → `[]`,
  EOF/SIGTERM → clean exit). Multi-flight safe via a reader/worker split so a
  slow encode never blocks the stdin drain. Device auto-select
  (`TRUSTY_DEVICE=cpu|gpu|auto` → mps/cuda/cpu, MPS default on Apple Silicon),
  fp32 default with `TRUSTY_PY_EMBED_FP16=1` opt-in, forwarded
  `TRUSTY_EMBED_BATCH_SIZE` with an MPS unified-memory clamp, pinned model
  revision, model load + one MPS warmup BEFORE the first reply. 384-dim,
  unit-norm, all-zero-guarded. Ships a torch-free pytest protocol-conformance
  suite plus a `real_model`-gated ≥0.999 cosine correctness test.
- **Rust launcher crate `trusty-embedderd-py`** (slice 3): a signable Mach-O
  binary discovered by the sibling/PATH/`TRUSTY_EMBEDDERD_PY_BIN` logic. It
  ensures the venv (slice 4) then `exec`s
  `<venv>/bin/python -m trusty_embed_sidecar --stdio`, inheriting stdio and
  forwarding `TRUSTY_EMBED_BATCH_SIZE`. Reuses trusty-search's
  `LazyEmbedderHandle` / `EmbedderSupervisor` with ZERO changes to the
  supervisor/stdio/protocol wire code.
- **Robust uv/venv bootstrap** (slice 4): locates `uv`
  (`TRUSTY_UV_BIN` → PATH), `uv python install` (pinned CPython 3.11),
  `uv venv`, and `uv pip sync` against a hashed requirements file exported
  from a committed, hashed `uv.lock` (torch 2.9.1 + sentence-transformers
  5.6.0, resolved for BOTH macOS-arm64 and linux-x86_64). The venv lives at
  `resolve_data_dir("trusty-search")/py-embedder/<lockfile-hash>/venv` (never
  the repo; honours `TRUSTY_DATA_DIR_OVERRIDE`). Disk-space precheck (~3 GB),
  bounded timeout (`TRUSTY_PY_BOOTSTRAP_TIMEOUT_SECS`, default 600) + one
  retry on transient failure, `flock` against concurrent bootstraps, and a
  `.ready` sentinel (written only after `uv pip sync` + an import+embed smoke
  test; records the lockfile hash).

### Notes

- Building this crate does NOT require torch or a venv — that is all runtime.
- On ANY bootstrap failure trusty-search logs a loud warning and falls back to
  the Rust ort embedder, so search never hard-fails.
- Follow-ups (slices 5-7): vendored/download-with-SHA256 `uv` acquisition,
  doctor polish, packaging + default-on-Apple-Silicon, and the bench/#24 soak.
