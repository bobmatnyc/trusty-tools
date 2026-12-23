//! Robust uv/venv bootstrap for the Python/MPS embedding sidecar (slice 4).
//!
//! Why: the sidecar needs torch + sentence-transformers in a reproducible,
//! pinned Python environment that lives OUTSIDE the repo (in the trusty-search
//! data dir) and is shared/keyed by the committed `uv.lock`'s content hash. A
//! first `trusty-search start` with `TRUSTY_EMBEDDER=python` eagerly builds
//! this venv; on ANY failure the caller (trusty-search) falls back to the Rust
//! ort path so search never hard-fails.
//!
//! What: [`ensure_venv`] / [`ensure_venv_eager`] materialize the embedded
//! Python project, locate `uv`, install a pinned CPython, create a venv, and
//! `uv pip sync` a hashed requirements file exported from the committed
//! `uv.lock`, then run an import+embed smoke test and write a `.ready`
//! sentinel (recording the lockfile hash). Robustness: disk-space precheck,
//! bounded timeout + one retry on transient failure, `flock` against
//! concurrent bootstraps, and a double-checked `.ready` fast path.
//!
//! Two-tier `.ready` recheck (fast-follow): `.ready` is trusted forever by
//! default, so a post-build corruption (broken native `.so`, an ABI shift, a
//! half-deleted directory) would otherwise route real traffic to a broken
//! interpreter. [`ensure_venv`] — called by the `trusty-embedderd-py` launcher
//! binary on EVERY respawn — rechecks with the CHEAP, torch-free
//! [`verify_venv_alive`] (interpreter liveness + an installed-package marker
//! file, no `import sentence_transformers`) so a respawn never re-pays torch's
//! import cost. [`ensure_venv_eager`] — called ONCE by trusty-search's daemon
//! at `start` — rechecks with the FULL [`verify_full_import_smoke`] (a real
//! `import sentence_transformers`) since that cost is paid only once per
//! daemon lifetime. See `verify_venv_alive`'s doc comment for the accepted
//! trade-off.
//!
//! Cross-platform lock note: the committed `uv.lock` is resolved for BOTH
//! macOS-arm64 and linux-x86_64 (see `python/pyproject.toml` `tool.uv.environments`).
//! At bootstrap time `uv export` narrows the lock to the *running* platform and
//! emits a hashed requirements file, which `uv pip sync` installs — so one
//! committed lock bootstraps reproducibly on either host.
//!
//! #12923: every ready return first makes `project/` equal the sources
//! embedded in this binary (`project_sync`), since the lock-keyed `.ready`
//! says nothing about them.
//!
//! Test: `bootstrap_tests.rs` covers hash stability, layout derivation, both
//! `.ready` fast paths (cheap and full recheck), the source refresh, and
//! disk/space/uv-missing error surfaces (no real torch/venv). The full venv
//! build is an `#[ignore]` e2e test.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use fs4::FileExt;
use include_dir::{include_dir, Dir};
use sha2::{Digest, Sha256};

use crate::spawn_retry::run_bounded_python_check;
// #12923: the embedded sources are synced on every ready return.
use project_sync::{ensure_project_current, materialize_project, replace_project_locked};
// #9971: typed build failures, so the caller retries a network failure only.
use crate::venv_error::{
    human_bytes, smoke_exit_with, step_exit, VenvBuildError, REQUIRED_FREE_BYTES,
    SMOKE_NETWORK_EXIT,
};

/// The Python project (pyproject + hashed uv.lock + `trusty_embed_sidecar`
/// package + tests) embedded into the binary and materialized at bootstrap.
static PY_PROJECT: Dir<'static> = include_dir!("$CARGO_MANIFEST_DIR/python");

/// Pinned CPython version `uv python install` provisions for the venv.
const PINNED_PYTHON: &str = "3.11";

/// Default bootstrap timeout (each uv step); override via
/// `TRUSTY_PY_BOOTSTRAP_TIMEOUT_SECS`.
const DEFAULT_BOOTSTRAP_TIMEOUT_SECS: u64 = 600;

/// Resolved paths for a bootstrapped (or to-be-bootstrapped) venv.
#[derive(Debug, Clone)]
pub struct VenvLayout {
    /// Base dir: `<data>/py-embedder/<lockfile-hash>/`.
    pub base: PathBuf,
    /// The materialized Python project dir (also the `PYTHONPATH` root so
    /// `python -m trusty_embed_sidecar` resolves the bundled package).
    pub project_dir: PathBuf,
    /// The venv directory.
    pub venv_dir: PathBuf,
    /// The venv's python interpreter.
    pub venv_python: PathBuf,
}

impl VenvLayout {
    fn ready_sentinel(&self) -> PathBuf {
        self.base.join(".ready")
    }
    fn lock_file(&self) -> PathBuf {
        self.base.join(".bootstrap.lock")
    }
}

/// Content hash of the embedded `uv.lock` (first 16 hex chars of its SHA-256).
///
/// Why: keys the venv directory so a lock change provisions a fresh venv and
/// the `.ready` sentinel can prove a venv matches the current lock.
pub fn lockfile_hash() -> String {
    let lock = PY_PROJECT
        .get_file("uv.lock")
        .expect("uv.lock must be embedded")
        .contents();
    let mut hasher = Sha256::new();
    hasher.update(lock);
    let digest = hasher.finalize();
    hex::encode(&digest[..8])
}

/// Compute the venv layout for the current lockfile hash under the trusty-search
/// data dir (honours `TRUSTY_DATA_DIR_OVERRIDE`). Creates no files.
pub fn resolve_layout() -> Result<VenvLayout> {
    let data = trusty_common::resolve_data_dir("trusty-search")
        .context("resolve trusty-search data dir for py-embedder venv")?;
    Ok(resolve_layout_in(&data))
}

/// The pure half of [`resolve_layout`]: derive the layout under an explicit
/// data dir. Creates no files, reads no environment.
///
/// Why (#4125 follow-up, review finding 2 on PR #4771): every test that merely
/// needed a layout in a tempdir had to reach [`resolve_layout`] through
/// `unsafe { std::env::set_var(TRUSTY_DATA_DIR_OVERRIDE) }` — a process-global
/// mutation with concurrent readers. Splitting the env lookup off lets those
/// tests state the directory directly, which removes the race rather than
/// isolating it.
/// Test: `resolve_layout_derives_paths_under_the_given_data_dir` (derivation),
/// `resolve_layout_places_venv_under_data_dir_and_hash` (that
/// [`resolve_layout`] feeds it the override-honouring data dir).
pub(crate) fn resolve_layout_in(data: &Path) -> VenvLayout {
    let base = data.join("py-embedder").join(lockfile_hash());
    let project_dir = base.join("project");
    let venv_dir = base.join("venv");
    let venv_python = if cfg!(windows) {
        venv_dir.join("Scripts").join("python.exe")
    } else {
        venv_dir.join("bin").join("python")
    };
    VenvLayout {
        base,
        project_dir,
        venv_dir,
        venv_python,
    }
}

/// Is this layout already fully bootstrapped for the current lock?
fn is_ready(layout: &VenvLayout) -> bool {
    let want = lockfile_hash();
    layout.venv_python.is_file()
        && fs::read_to_string(layout.ready_sentinel())
            .map(|s| s.trim() == want)
            .unwrap_or(false)
}

fn bootstrap_timeout() -> Duration {
    let secs = std::env::var("TRUSTY_PY_BOOTSTRAP_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(DEFAULT_BOOTSTRAP_TIMEOUT_SECS);
    Duration::from_secs(secs)
}

/// FIRST-attempt bound on the FULL import recheck (see
/// [`verify_full_import_smoke`]) — the eager, once-per-daemon-start path only.
/// A recheck that outlives this is retried once with
/// [`FULL_RECHECK_RETRY_TIMEOUT`], never failed outright (#4125).
const FULL_RECHECK_TIMEOUT: Duration = Duration::from_secs(10);

/// Bound on the ONE retry of the full import recheck (#4125).
///
/// Why: the eager recheck runs while trusty-search's daemon is simultaneously
/// warm-booting hundreds of indexes, so torch's import routinely outlives the
/// first, deliberately-short budget under purely self-inflicted startup
/// contention. Retrying with a budget several times larger — rather than
/// raising the first one, which would just move the same fixed-budget cliff —
/// lets an intact-but-starved venv finish and prove itself, and it costs the
/// extra wait only on the rare boot that needs it. The killed first attempt
/// also leaves the interpreter and torch's shared objects warm in the page
/// cache, so the retry is typically far faster than the attempt it follows.
const FULL_RECHECK_RETRY_TIMEOUT: Duration = Duration::from_secs(60);

/// What a bounded venv recheck actually established (#4125).
///
/// Why: the recheck helpers used to return a bare `bool`, which forced a
/// timeout to be reported as `false` — i.e. as PROOF the venv is broken. It is
/// not proof of anything: it means the check ran out of time. Under the
/// daemon's own warm-boot contention that misreading fired on nearly every
/// start, condemning a perfectly intact venv to a full rebuild (which then hard
/// -failed on `uv` discovery and pinned the daemon on ort for its lifetime).
/// This is the same "slow is not broken" conflation #4333 fixed for a corpus
/// open timeout being reported as a corrupt corpus; the fix is the same shape —
/// make the transient outcome a distinct, named third state that callers must
/// handle deliberately.
/// What: [`Passed`](Self::Passed) and [`Failed`](Self::Failed) are real
/// evidence (the check ran to completion); [`Indeterminate`](Self::Indeterminate)
/// is the absence of evidence and is produced only by a timeout.
/// Test: `bounded_python_check_classifies_timeout_apart_from_failure`,
/// `ensure_venv_does_not_rebuild_on_an_indeterminate_recheck`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RecheckOutcome {
    /// The check completed and the venv proved itself.
    Passed,
    /// The check completed and the venv failed it — a spawn error, a poll
    /// error, or a non-zero exit. Real evidence of a broken venv.
    Failed,
    /// The check did not complete within its budget. Evidence of nothing: the
    /// venv may be perfectly intact and merely starved of CPU/IO.
    Indeterminate,
}

impl RecheckOutcome {
    /// May the already-`.ready` venv be reused on this outcome?
    ///
    /// Why (#4125): only [`Failed`](Self::Failed) is evidence against the venv.
    /// An [`Indeterminate`](Self::Indeterminate) result must NOT trigger a
    /// rebuild — the `.ready` sentinel was written only after a real
    /// import+embed smoke test passed, and a timed-out recheck adds no
    /// information that contradicts it. The residual risk (trusting a venv that
    /// is genuinely broken AND slow) is already covered downstream and
    /// unchanged: the caller's readiness probe forces a real embed through the
    /// supervisor before anything hot-swaps to python, and a failure there
    /// leaves search on ort exactly as a failed rebuild would — but without
    /// destroying a working venv on the way.
    /// What: `true` for `Passed` and `Indeterminate`, `false` for `Failed`.
    /// Test: `ensure_venv_does_not_rebuild_on_an_indeterminate_recheck`,
    /// `ensure_venv_eager_rebuilds_when_full_recheck_fails`.
    fn trusts_venv(self) -> bool {
        !matches!(self, RecheckOutcome::Failed)
    }
}

/// Bound on the cheap, torch-free liveness recheck (see [`verify_venv_alive`])
/// — the per-respawn hot-path check. Shorter than [`FULL_RECHECK_TIMEOUT`]
/// since it only waits on interpreter startup, never an import of torch.
const LIVENESS_CHECK_TIMEOUT: Duration = Duration::from_secs(5);

/// Ensure a ready venv exists and return its layout — the PER-RESPAWN path.
///
/// Ready also means `project/` equals this binary's embedded sources; a
/// refresh that fails is an error (#12923).
///
/// Called by the `trusty-embedderd-py` launcher binary on EVERY spawn
/// (initial lazy spawn, crash-restart, post-idle-shutdown re-spawn) — a
/// short-lived process that `exec`s into python immediately after this
/// returns. Fast path (no lock): if `.ready` matches the current lock, the
/// venv python exists, AND the venv passes the CHEAP, torch-free
/// [`verify_venv_alive`] liveness check, return immediately. Otherwise flock
/// the base dir and (re)build. Idempotent and safe under concurrent callers.
///
/// See [`ensure_venv_eager`] for the once-per-daemon-start variant that pays
/// for a full `import sentence_transformers` recheck instead — deliberately
/// NOT done here; see [`verify_venv_alive`]'s doc comment for why.
pub fn ensure_venv() -> Result<VenvLayout> {
    ensure_venv_checked(RecheckDepth::Liveness)
}

/// Ensure a ready venv exists and return its layout — the EAGER,
/// once-per-daemon-start path.
///
/// Called exactly once by trusty-search's long-lived daemon process at
/// `start` (`commands/start/embedder.rs`'s `TRUSTY_EMBEDDER=python` arm).
/// Identical to [`ensure_venv`] except the `.ready` fast-path recheck is the
/// FULL [`verify_full_import_smoke`] (imports `sentence_transformers`, i.e.
/// torch) rather than the cheap liveness check — worth the one-time cost here
/// because it runs once per daemon lifetime, not once per respawn, and
/// catches a torch-internal corruption (bad `.so`, ABI shift) that the cheap
/// check cannot.
pub fn ensure_venv_eager() -> Result<VenvLayout> {
    ensure_venv_checked(RecheckDepth::FullImport)
}

/// How thoroughly to recheck an already-`.ready` venv before trusting it —
/// see [`ensure_venv`] vs [`ensure_venv_eager`].
#[derive(Clone, Copy)]
enum RecheckDepth {
    /// Cheap, torch-free interpreter-liveness + marker-file check
    /// ([`verify_venv_alive`]). Used on every respawn.
    Liveness,
    /// Full `import sentence_transformers` (imports torch)
    /// ([`verify_full_import_smoke`]). Used once, at eager daemon-start.
    FullImport,
}

impl RecheckDepth {
    fn verify(self, layout: &VenvLayout) -> RecheckOutcome {
        match self {
            RecheckDepth::Liveness => verify_venv_alive(layout),
            RecheckDepth::FullImport => verify_full_import_smoke(layout),
        }
    }
}

fn ensure_venv_checked(depth: RecheckDepth) -> Result<VenvLayout> {
    ensure_venv_verified(&|layout| depth.verify(layout))
}

/// [`ensure_venv_checked`] with the recheck itself injected (#4125).
///
/// Why: the behaviour that matters — an [`RecheckOutcome::Indeterminate`]
/// recheck must NOT trigger a rebuild — is otherwise only reachable by actually
/// exhausting the production budgets (70 s of real waiting). The seam lets a
/// test assert the decision directly, in milliseconds, for every outcome.
/// What: identical to [`ensure_venv_checked`]; `verify` replaces
/// `depth.verify`.
/// Test: `ensure_venv_does_not_rebuild_on_an_indeterminate_recheck`.
fn ensure_venv_verified(verify: &dyn Fn(&VenvLayout) -> RecheckOutcome) -> Result<VenvLayout> {
    let layout = resolve_layout()?;

    // Fast path — already built for this lock.
    //
    // Why the extra recheck beyond `is_ready`: `.ready` is a sentinel written
    // once, at the end of a successful build, and trusted forever after. If
    // the venv is corrupted *after* that (a broken native `.so`, an ABI shift
    // from an OS/Xcode upgrade, a half-deleted directory) the stale sentinel
    // would keep routing real embed traffic to a broken interpreter instead
    // of falling back to the Rust ort path. `depth` controls how thoroughly
    // that recheck looks (see `RecheckDepth`).
    if is_ready(&layout) {
        match verify(&layout) {
            RecheckOutcome::Passed => {
                tracing::debug!(venv = %layout.venv_dir.display(), "py-embedder venv already ready");
                // #12923: `.ready` keys the venv only; sync the sources too.
                ensure_project_current(&layout)?;
                return Ok(layout);
            }
            // #4125: a recheck that ran out of time is not evidence the venv is
            // broken — reuse it instead of rebuilding on a timeout.
            RecheckOutcome::Indeterminate => {
                tracing::warn!(
                    venv = %layout.venv_dir.display(),
                    "py-embedder: `.ready` recheck did not finish in time (startup \
                     contention, not a failed import) — reusing the venv; a genuinely \
                     broken venv is still caught by the caller's readiness probe (#4125)"
                );
                // #12923: `.ready` keys the venv only; sync the sources too.
                ensure_project_current(&layout)?;
                return Ok(layout);
            }
            RecheckOutcome::Failed => tracing::warn!(
                venv = %layout.venv_dir.display(),
                "py-embedder: `.ready` sentinel present but the venv failed its \
                 recheck (possibly corrupted) — rebuilding"
            ),
        }
    }

    // A concurrent builder in another process (or trusty-search instance)
    // holds the flock while it works; we block until it releases, then
    // re-check `.ready`.
    let lock_file = acquire_bootstrap_lock(&layout)?;

    // Double-checked: another process may have finished while we waited.
    let result = (|| {
        // #4125: `trusts_venv()` (not a bare bool) so a timed-out re-verify of a
        // venv another process just finished building reuses it rather than
        // starting a second, redundant rebuild.
        if is_ready(&layout) && verify(&layout).trusts_venv() {
            tracing::info!("py-embedder: venv became ready while awaiting lock — reusing");
            // #12923: already under the flock, so swap without re-locking.
            return Ok(replace_project_locked(&layout)?);
        }
        build_venv(&layout)
    })();

    let _ = FileExt::unlock(&lock_file);
    result?;
    Ok(layout)
}

/// Create the base dir, open `.bootstrap.lock` and take the exclusive
/// cross-process flock on it. Shared by the venv build and the #12923 source
/// refresh, so the two never run at once. Unlock with `FileExt::unlock`.
fn acquire_bootstrap_lock(layout: &VenvLayout) -> Result<fs::File> {
    fs::create_dir_all(&layout.base)
        .with_context(|| format!("create venv base dir {}", layout.base.display()))?;
    let lock_file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(layout.lock_file())
        .with_context(|| format!("open bootstrap lock {}", layout.lock_file().display()))?;
    tracing::info!("py-embedder: acquiring bootstrap lock (flock)…");
    FileExt::lock_exclusive(&lock_file).context("flock the py-embedder bootstrap lock")?;
    Ok(lock_file)
}

/// The venv's site-packages directory (standard `<venv>/lib/pythonX.Y/site-packages`
/// layout on macOS/Linux, `<venv>\Lib\site-packages` on Windows).
fn site_packages_dir(layout: &VenvLayout) -> PathBuf {
    if cfg!(windows) {
        layout.venv_dir.join("Lib").join("site-packages")
    } else {
        layout
            .venv_dir
            .join("lib")
            .join(format!("python{PINNED_PYTHON}"))
            .join("site-packages")
    }
}

/// Cheap, torch-free liveness check for the per-respawn hot path.
///
/// Why (fast-follow: the prior version of this recheck ran
/// `import sentence_transformers`, which transitively imports torch — on
/// EVERY respawn via `ensure_venv`, called by the short-lived launcher binary
/// each time the supervisor spawns it. That duplicated a large slice of the
/// sidecar's cold-start cost (torch's own import is the dominant chunk of
/// `t_import` in `model.py`'s startup log) on every single respawn and
/// undercut the whole point of a longer idle-shutdown window
/// (`TRUSTY_EMBEDDERD_PY_IDLE_SHUTDOWN_SECS`, default 1800s): a "cheap" cold
/// restart that pays torch's import cost twice (once here, once for real in
/// `build_encoder`). This check instead only proves (1) the installed-package
/// marker is present on disk — catches a half-deleted venv — and (2) the
/// interpreter itself starts and runs cleanly — catches a broken interpreter
/// binary or a missing/incompatible shared library severe enough to crash
/// python at startup — WITHOUT ever importing torch.
///
/// Accepted trade-off: this cannot detect a torch-internal-only breakage that
/// leaves the bare interpreter working (e.g. a corrupted torch `.so` from an
/// ABI shift, with `python -c "import sys"` still exiting 0). That deeper
/// check still runs once per daemon lifetime via [`verify_full_import_smoke`]
/// (see [`ensure_venv_eager`]); a respawn that hits this residual gap still
/// fails safely one request later — `build_encoder`'s non-zero-exit-on-
/// failure contract (`__main__.py`) surfaces it as a failed startup probe,
/// which the supervisor's crash-restart/backoff already handles.
///
/// What: (1) `<venv>/lib/pythonX.Y/site-packages/sentence_transformers` must
/// exist as a directory (a cheap `Path::is_dir`, no process spawn); (2)
/// `<venv>/bin/python -c "import sys; sys.exit(0)"` must exit 0 within
/// [`LIVENESS_CHECK_TIMEOUT`] — proves the interpreter starts and runs
/// without touching torch. A timeout yields
/// [`RecheckOutcome::Indeterminate`], never `Failed` (#4125).
/// Test: `verify_venv_alive_*` in `bootstrap_tests.rs`.
fn verify_venv_alive(layout: &VenvLayout) -> RecheckOutcome {
    if !site_packages_dir(layout)
        .join("sentence_transformers")
        .is_dir()
    {
        tracing::warn!("py-embedder: liveness-recheck: sentence_transformers marker missing from site-packages");
        return RecheckOutcome::Failed;
    }
    run_bounded_python_check(
        &layout.venv_python,
        &["-c", "import sys; sys.exit(0)"],
        LIVENESS_CHECK_TIMEOUT,
        "liveness-recheck",
    )
}

/// Full import recheck of an already-`.ready` venv — the eager,
/// once-per-daemon-start path only (see [`ensure_venv_eager`]).
///
/// What: runs `<venv>/bin/python -c "import sentence_transformers"` — an
/// import only, NOT a full embed (no model download/load, no torch device
/// init) — bounded by [`FULL_RECHECK_TIMEOUT`]. A spawn failure or non-zero
/// exit is [`RecheckOutcome::Failed`] (the caller rebuilds; if the rebuild
/// itself fails that error propagates so `commands/start/embedder.rs`'s
/// fall-back-to-ort path fires — the venv is never trusted on a failed
/// recheck).
///
/// #4125: a timeout is NOT such a failure. This check runs while
/// trusty-search's daemon warm-boots hundreds of indexes, and torch's import
/// routinely outlives a short fixed budget under that self-inflicted
/// contention. So an over-budget first attempt is retried ONCE with
/// [`FULL_RECHECK_RETRY_TIMEOUT`], and a second over-budget attempt reports
/// [`RecheckOutcome::Indeterminate`] rather than `Failed` — see
/// [`RecheckOutcome::trusts_venv`] for what the caller then does and why that
/// is safe.
///
/// Deliberately does NOT set `current_dir`/`PYTHONPATH` to `project_dir` (unlike
/// [`smoke_test`], which imports our own bundled `trusty_embed_sidecar`
/// package): this only imports the venv's own installed `sentence_transformers`
/// from site-packages, so it stays correct even if `project_dir` were ever
/// missing (e.g. manually deleted) while the venv itself is intact.
/// Test: `verify_full_import_smoke_false_when_stub_exits_nonzero`,
/// `full_import_recheck_retries_once_before_reporting_indeterminate`,
/// `full_import_recheck_retry_lets_a_starved_venv_prove_itself`.
fn verify_full_import_smoke(layout: &VenvLayout) -> RecheckOutcome {
    verify_full_import_smoke_bounded(layout, FULL_RECHECK_TIMEOUT, FULL_RECHECK_RETRY_TIMEOUT)
}

/// [`verify_full_import_smoke`] with both budgets supplied by the caller, so
/// tests can drive the timeout/retry path in milliseconds instead of the 70 s
/// the production budgets would take (#4125).
fn verify_full_import_smoke_bounded(
    layout: &VenvLayout,
    first: Duration,
    retry: Duration,
) -> RecheckOutcome {
    let args = ["-c", "import sentence_transformers"];
    recheck_with_one_retry(first, retry, &|budget, label| {
        run_bounded_python_check(&layout.venv_python, &args, budget, label)
    })
}

/// The retry POLICY behind [`verify_full_import_smoke_bounded`], with the check
/// itself injected (#4125 follow-up, review finding 3 on PR #4771).
///
/// Why: the policy — "an over-budget first attempt buys a second, larger
/// attempt; a decided outcome is returned as-is" — is about ORDERING and
/// BUDGETS, not about elapsed time. Asserting it through a real sleeping
/// subprocess forced the tests to bet that a stub could fork and record itself
/// inside a wall-clock budget, which is a race on a loaded machine and had
/// already been widened from 200 ms to 1500 ms once. With the check injected a
/// test names the exact call count and the exact budget each call received,
/// with no clock involved at all.
/// What: runs `check(first, …)`; on [`RecheckOutcome::Indeterminate`] — and
/// only then — runs `check(retry, …)` once and returns that. Any decided
/// outcome short-circuits.
/// Test: `full_import_recheck_retries_once_before_reporting_indeterminate`,
/// `full_import_recheck_retry_lets_a_starved_venv_prove_itself`,
/// `full_import_recheck_does_not_retry_a_decided_outcome`.
fn recheck_with_one_retry(
    first: Duration,
    retry: Duration,
    check: &dyn Fn(Duration, &str) -> RecheckOutcome,
) -> RecheckOutcome {
    match check(first, "full-import-recheck") {
        // #4125: over budget once means "slow", not "broken" — give it a
        // materially larger budget before drawing any conclusion at all.
        RecheckOutcome::Indeterminate => {
            tracing::info!(
                "py-embedder: full-import-recheck exceeded {:?} (daemon startup \
                 contention) — retrying once with {:?} before concluding anything",
                first,
                retry
            );
            check(retry, "full-import-recheck (retry)")
        }
        decided => decided,
    }
}

/// The full build (called under the flock, after the ready re-check failed).
fn build_venv(layout: &VenvLayout) -> Result<()> {
    precheck_disk_space(&layout.base)?;
    // #9468: the uv cache sits beside the per-hash dirs under `py-embedder/`.
    let py_root = layout.base.parent().context("venv base has no parent")?;
    // #9966: with no uv anywhere, fetch the pinned one unless TRUSTY_UV_FETCH=0.
    let uv = crate::uv_fetch::locate_or_fetch_uv(&|| Ok(py_root.to_path_buf()))?;
    build_venv_with(layout, &uv)
}

/// The build steps after the disk precheck and the uv lookup, with `uv`
/// injected so a test can drive two attempts through a fake (#9971).
/// Test: `a_build_after_a_failed_sync_starts_over_the_partial_venv`.
fn build_venv_with(layout: &VenvLayout, uv: &Path) -> Result<()> {
    materialize_project(&layout.project_dir)?;

    // Isolate uv's provisioned CPython + cache under the data dir so the venv
    // is fully self-contained and honours TRUSTY_DATA_DIR_OVERRIDE.
    let uv_python_dir = layout.base.join("uv-python");
    let requirements = layout.project_dir.join("requirements.txt");

    tracing::warn!(
        "py-embedder: bootstrapping Python/MPS sidecar venv at {} — this is a \
         one-time ~2-3 GB download (torch + sentence-transformers); set \
         TRUSTY_EMBEDDER back to unset/stdio to use the Rust ort path instead",
        layout.venv_dir.display()
    );

    // 1. Pinned CPython.
    run_uv_step(
        uv,
        &["python", "install", PINNED_PYTHON],
        &layout.project_dir,
        &uv_python_dir,
    )?;
    // 2. venv. #9971: over a clean dir — uv refuses an existing venv.
    clear_unready_venv(layout)?;
    run_uv_step(
        uv,
        &[
            "venv",
            layout.venv_dir.to_str().context("venv path utf8")?,
            "--python",
            PINNED_PYTHON,
        ],
        &layout.project_dir,
        &uv_python_dir,
    )?;
    // 3. Export the committed, hashed uv.lock → a platform-narrowed hashed
    //    requirements file.
    run_uv_step(
        uv,
        &[
            "export",
            "--frozen",
            "--no-emit-project",
            "--format",
            "requirements-txt",
            "-o",
            requirements.to_str().context("requirements path utf8")?,
        ],
        &layout.project_dir,
        &uv_python_dir,
    )?;
    // 4. uv pip sync into the venv from the hashed requirements.
    run_uv_step(
        uv,
        &[
            "pip",
            "sync",
            "--python",
            layout.venv_python.to_str().context("venv python utf8")?,
            requirements.to_str().context("requirements path utf8")?,
        ],
        &layout.project_dir,
        &uv_python_dir,
    )?;

    smoke_test(layout)?;

    // Write the sentinel LAST, recording the lock hash. Its presence is the
    // only signal `is_ready` trusts.
    let mut f = fs::File::create(layout.ready_sentinel()).with_context(|| {
        format!(
            "write .ready sentinel {}",
            layout.ready_sentinel().display()
        )
    })?;
    f.write_all(lockfile_hash().as_bytes())?;
    tracing::info!(venv = %layout.venv_dir.display(), "py-embedder: venv bootstrap complete");
    Ok(())
}

/// Remove the venv dir a failed, never-ready build left behind (#9971).
///
/// Why: a retried build ran `uv venv` over the previous attempt's venv, and
/// uv (0.11.16 and the pinned 0.12.23) refuses an existing venv without
/// `--clear`, so the retry failed permanently at step 2. Removing the dir
/// works with every uv version, unlike a flag older uv lacks.
/// What: a no-op while `.ready` exists (that venv is never cleared here) or
/// when there is no venv dir. Otherwise removes only `layout.venv_dir` — a
/// symlink there is unlinked, not followed. The caller holds the bootstrap
/// flock.
/// Test: `a_build_after_a_failed_sync_starts_over_the_partial_venv`,
/// `clear_unready_venv_spares_a_ready_venv_and_its_siblings`.
fn clear_unready_venv(layout: &VenvLayout) -> Result<()> {
    if layout.ready_sentinel().exists() || fs::symlink_metadata(&layout.venv_dir).is_err() {
        return Ok(());
    }
    tracing::info!(
        venv = %layout.venv_dir.display(),
        "py-embedder: removing the unfinished venv a failed build left behind"
    );
    fs::remove_dir_all(&layout.venv_dir)
        .with_context(|| format!("remove unfinished venv {}", layout.venv_dir.display()))
}

/// Precheck: refuse to start a ~3 GB build with insufficient free space.
fn precheck_disk_space(base: &Path) -> Result<()> {
    // fs4::available_space needs an existing path; base is created by caller.
    match fs4::available_space(base) {
        Ok(free) if free < REQUIRED_FREE_BYTES => Err(VenvBuildError::InsufficientDisk {
            path: base.to_path_buf(),
            free_bytes: free,
        }
        .into()),
        Ok(free) => {
            tracing::debug!(free = %human_bytes(free), "py-embedder: disk-space precheck ok");
            Ok(())
        }
        Err(e) => {
            // Non-fatal: proceed (a real out-of-space will still fail loudly at pip sync).
            tracing::warn!(
                "py-embedder: disk-space precheck could not stat {}: {e}",
                base.display()
            );
            Ok(())
        }
    }
}

/// Locate `uv`: `TRUSTY_UV_BIN` → live `PATH` → the well-known daemon bin dirs
/// → the verified pinned cache under `<data>/py-embedder/uv/`. It never
/// fetches (#9966): `trusty-search doctor` calls it and must stay read-only.
/// With nothing found the error is `UvError::NotInstalled` (the bootstrap
/// would fetch) or, with `TRUSTY_UV_FETCH=0`, `UvError::Disabled`.
/// `build_venv` fetches through `uv_fetch::locate_or_fetch_uv` instead.
///
/// Why (#4125): this used to be a bare `which::which("uv")`, i.e. live-`PATH`
/// only. trusty-search's daemon runs under launchd, whose plist sets no `PATH`
/// and whose default omits `/opt/homebrew/bin` — where `uv` is installed. So on
/// the daemon (and ONLY on the daemon; an interactive `trusty-search start`
/// inherits a login shell's `PATH` and works fine) every bootstrap that reached
/// this function hard-failed with "`uv` not found on PATH", and the daemon
/// stayed on ort for the rest of its lifetime. This is the exact bug class
/// #1298 already fixed for `tmux`/`claude` lookups — which is what
/// [`trusty_common::bin_resolve::resolve_binary`] exists for, complete with the
/// `/opt/homebrew/bin` fallback. It was simply never wired up here.
/// What: delegates to that shared resolver, which tries the live `PATH` first
/// and then the well-known daemon bin dirs (Homebrew, `~/.local/bin`,
/// `~/.cargo/bin`, the system dirs).
/// Test: `locate_uv_rejects_bad_explicit_override` (env-override arm),
/// `locate_uv_refuses_a_tampered_cached_uv`,
/// `locate_uv_with_no_uv_and_the_fetch_on_never_fetches`. The fallback this now
/// depends on is covered by trusty-common's own
/// resolve_binary_finds_a_binary_outside_the_process_path.
pub fn locate_uv() -> Result<PathBuf> {
    // The `py-embedder` root is resolved lazily, so an installed uv needs no data dir.
    // #9966: no fetch here; only `build_venv` may download uv.
    crate::uv_fetch::locate_installed_uv(&|| {
        let data = trusty_common::resolve_data_dir("trusty-search")
            .context("resolve trusty-search data dir for the uv cache")?;
        Ok(data.join("py-embedder"))
    })
}

/// Run one uv subcommand with a bounded timeout and ONE retry on a transient
/// (non-zero exit / spawn) failure — most bootstrap failures are transient
/// network hiccups on the first attempt.
fn run_uv_step(uv: &Path, args: &[&str], cwd: &Path, uv_python_dir: &Path) -> Result<()> {
    let timeout = bootstrap_timeout();
    let mut last_err = None;
    for attempt in 1..=2 {
        match run_with_timeout(uv, args, cwd, uv_python_dir, timeout) {
            Ok(()) => return Ok(()),
            Err(e) => {
                tracing::warn!(
                    "py-embedder: uv {} failed (attempt {attempt}/2): {e:#}",
                    args.first().copied().unwrap_or("")
                );
                last_err = Some(e);
                if attempt == 1 {
                    std::thread::sleep(Duration::from_secs(2));
                }
            }
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow!("uv step failed")))
}

/// Spawn a uv command, poll for completion under a deadline, and kill on timeout.
fn run_with_timeout(
    uv: &Path,
    args: &[&str],
    cwd: &Path,
    uv_python_dir: &Path,
    timeout: Duration,
) -> Result<()> {
    tracing::info!("py-embedder: uv {}", args.join(" "));
    let mut cmd = Command::new(uv);
    cmd.args(args)
        .current_dir(cwd)
        .env("UV_PYTHON_INSTALL_DIR", uv_python_dir)
        // Never let uv reach for a system/managed python outside our pin.
        .env("UV_PYTHON_PREFERENCE", "only-managed")
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit());
    let mut child = cmd
        .spawn()
        .with_context(|| format!("spawn uv {}", args.join(" ")))?;

    let start = Instant::now();
    loop {
        match child.try_wait().context("poll uv child")? {
            Some(status) => {
                if status.success() {
                    return Ok(());
                }
                // #9971: a failed download step is retried unless disk is low.
                return Err(step_exit(args, status.to_string(), cwd).into());
            }
            None => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    // #9971: a stalled step (the torch download) is transient.
                    return Err(VenvBuildError::Timeout {
                        step: format!("uv {}", args.join(" ")),
                        secs: timeout.as_secs(),
                    }
                    .into());
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }
}

/// The smoke test's Python. `argv[1]` is the exit code for a network failure
/// during the model download (#9971).
///
/// The chain walk accepts httpx transport errors and builtin
/// `ConnectionError`/`TimeoutError`, except hub offline mode. huggingface_hub
/// 1.24 closes its shared client on `httpx.ConnectError` and then retries on
/// the closed client, which raises an untyped `RuntimeError`; the no-op
/// `close_session` keeps the `ConnectError` in the chain.
const SMOKE_CODE: &str = r#"import sys
def _net(e):
    off = getattr(sys.modules.get("huggingface_hub.errors"), "OfflineModeIsEnabled", None)
    tr = getattr(sys.modules.get("httpx"), "TransportError", None)
    seen = set()
    while e is not None and id(e) not in seen:
        seen.add(id(e))
        if off is not None and isinstance(e, off):
            return False
        if isinstance(e, (ConnectionError, TimeoutError)) or (tr is not None and isinstance(e, tr)):
            return True
        e = e.__cause__ or e.__context__
    return False
try:
    import huggingface_hub.utils._http as _hub_http
    _hub_http.close_session = lambda: None
except Exception:
    pass
from trusty_embed_sidecar.model import build_encoder
try:
    enc = build_encoder(log=lambda m: print(m))
except Exception as e:
    if _net(e):
        import traceback
        traceback.print_exc()
        sys.exit(int(sys.argv[1]))
    raise
v = enc(['trusty smoke test'])
assert len(v) == 1 and len(v[0]) == 384 and any(v[0]), 'bad embedding'
print('SMOKE_OK')
"#;

/// Import + one-embed smoke test in the freshly built venv. Loads torch, the
/// pinned model, and embeds a probe — proving the venv is genuinely usable
/// before `.ready` is written.
/// #9971: a network failure during the model download exits
/// [`SMOKE_NETWORK_EXIT`] and is transient (`smoke_exit_with`).
/// Test: `a_smoke_test_network_exit_is_transient_and_other_exits_permanent`.
fn smoke_test(layout: &VenvLayout) -> Result<()> {
    tracing::info!("py-embedder: running import+embed smoke test…");
    let timeout = bootstrap_timeout();
    let net_exit = SMOKE_NETWORK_EXIT.to_string();
    let mut cmd = Command::new(&layout.venv_python);
    cmd.args(["-c", SMOKE_CODE, &net_exit])
        .current_dir(&layout.project_dir)
        .env("PYTHONPATH", &layout.project_dir)
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit());
    let mut child = cmd.spawn().context("spawn venv python smoke test")?;
    let start = Instant::now();
    loop {
        match child.try_wait().context("poll smoke test")? {
            Some(status) if status.success() => return Ok(()),
            Some(status) => {
                let dir = &layout.project_dir;
                let free = fs4::available_space(dir).ok();
                return Err(smoke_exit_with(
                    status.code(),
                    status.to_string(),
                    dir,
                    free,
                ));
            }
            None => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    // #9971: the first smoke test downloads the model; a stall is transient.
                    return Err(VenvBuildError::Timeout {
                        step: "py-embedder smoke test".to_string(),
                        secs: timeout.as_secs(),
                    }
                    .into());
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }
}

#[path = "project_sync.rs"]
mod project_sync;

#[cfg(test)]
#[path = "bootstrap_tests.rs"]
mod tests;
