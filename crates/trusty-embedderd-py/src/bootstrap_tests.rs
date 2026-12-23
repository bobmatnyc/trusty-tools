//! Unit tests for the bootstrap module — no torch, no venv, no network.

use super::*;
use std::cell::{Cell, RefCell};

/// Marker env var identifying the isolated child process. Set by
/// [`isolate_in_child_process`] on the spawned command, never in-process.
const CHILD_MARKER: &str = "TRUSTY_EMBEDDERD_PY_ISOLATED_CHILD";

/// Run this test's body in a dedicated child process that runs this one test
/// alone, so the process-global env vars the body sets have no concurrent
/// reader.
///
/// Why (#4125 follow-up, review finding 2 on PR #4771): every test below that
/// touches `TRUSTY_DATA_DIR_OVERRIDE` or `TRUSTY_UV_BIN` mutates
/// process-global state with `unsafe { std::env::set_var }`. The previous
/// guard was a crate-local `ENV_LOCK` mutex, which — exactly like `#[serial]`,
/// as #4213 and #3954 established — only excludes the OTHER tests that take
/// the same lock. Every non-participating test in the binary kept running
/// inside the window, and `set_var`/`remove_var` are unsound in the presence
/// of any concurrent reader regardless of which tests those are. A lock that
/// does not cover the readers makes a racy test quieter, not correct.
/// What: in the parent, re-executes the current test binary with this test's
/// exact name (`--exact`, `--test-threads=1`) and [`CHILD_MARKER`] supplied
/// through [`Command::env`] at spawn, then asserts the child exited
/// successfully and returns `false` so the parent skips the body. In the child
/// returns `true`: it is the only test in that process, so nothing else can
/// read or clobber what the body sets. The child's output is replayed on the
/// parent's streams, so a failing assertion prints exactly as it would
/// in-process.
///
/// The parent additionally asserts the child ran EXACTLY one test. `--exact`
/// with a stale name (a renamed test) would otherwise match nothing, exit 0,
/// and turn this guard into a silent no-op — a vacuum failure worse than the
/// race it replaces.
/// Test: every env-touching test in this file routes through it;
/// [`assert_isolated`] makes that mechanical.
fn isolate_in_child_process(test_name: &str) -> bool {
    if std::env::var_os(CHILD_MARKER).is_some() {
        return true;
    }
    let exe = std::env::current_exe().expect("current test binary path");
    let out = std::process::Command::new(&exe)
        .args([test_name, "--exact", "--nocapture", "--test-threads=1"])
        .env(CHILD_MARKER, "1")
        .output()
        .unwrap_or_else(|e| panic!("spawn isolated child {}: {e}", exe.display()));
    let stdout = String::from_utf8_lossy(&out.stdout);
    eprint!("{stdout}{}", String::from_utf8_lossy(&out.stderr));
    assert!(
        out.status.success(),
        "isolated child run of `{test_name}` failed ({}) — see its output \
         above for the actual assertion failure",
        out.status
    );
    assert!(
        stdout.contains("test result: ok. 1 passed"),
        "isolated child for `{test_name}` did not run exactly one test — the \
         name passed to isolate_in_child_process is stale (test renamed?), so \
         the body never executed and this guard proved nothing"
    );
    false
}

/// Refuse to mutate the environment outside an isolated child process.
///
/// Why (#4125 follow-up): the isolation above is only as good as its coverage.
/// A test added later that calls [`with_data_override`] or [`deny_uv`] without
/// the guard would silently reintroduce the race. This turns that mistake into
/// an immediate, self-explaining failure instead.
fn assert_isolated() {
    assert!(
        std::env::var_os(CHILD_MARKER).is_some(),
        "this helper mutates process-global env — the calling test must first \
         return early on `!isolate_in_child_process(\"<full::test::path>\")` (#4125)"
    );
}

fn with_data_override<T>(dir: &Path, f: impl FnOnce() -> T) -> T {
    assert_isolated();
    unsafe { std::env::set_var(trusty_common::data_dir::DATA_DIR_OVERRIDE_ENV, dir) };
    let out = f();
    unsafe { std::env::remove_var(trusty_common::data_dir::DATA_DIR_OVERRIDE_ENV) };
    out
}

/// Point `TRUSTY_UV_BIN` at nothing, so any rebuild attempt fails immediately
/// instead of starting a real multi-GB torch download.
fn deny_uv() {
    assert_isolated();
    unsafe { std::env::set_var("TRUSTY_UV_BIN", "/nonexistent/uv/binary") };
}

/// Undo [`deny_uv`].
fn allow_uv() {
    assert_isolated();
    unsafe { std::env::remove_var("TRUSTY_UV_BIN") };
}

/// Write a fake, executable "venv python" shell script at `path` with `body`
/// as its script contents (no shebang needed — the caller invokes it directly
/// and the kernel's `#!` handling takes over when a shebang line is present).
/// Real venv interpreters are always executable; a plain `fs::write` is not
/// (mode 0o644), so tests that spawn the fake stub must set the exec bit
/// explicitly or every spawn attempt fails with "permission denied".
/// On unix the shared writer keeps every write fd out of this process, so a
/// sibling test's fork cannot fail the later exec with ETXTBSY (#10248).
fn write_fake_venv_python(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    // See #10248
    #[cfg(unix)]
    trusty_common::exec_stub::write_executable(path, body).unwrap();
    #[cfg(not(unix))]
    fs::write(path, body).unwrap();
}

/// Create the site-packages marker directory `verify_venv_alive` checks for
/// (`<venv>/lib/pythonX.Y/site-packages/sentence_transformers/`) so
/// lightweight-liveness-check tests can simulate "the package is installed"
/// without a real `uv pip sync`.
fn write_site_packages_marker(layout: &VenvLayout) {
    let marker = super::site_packages_dir(layout).join("sentence_transformers");
    fs::create_dir_all(&marker).unwrap();
}

#[test]
fn lockfile_hash_is_stable_and_hex() {
    let h1 = lockfile_hash();
    let h2 = lockfile_hash();
    assert_eq!(h1, h2, "hash must be deterministic");
    assert_eq!(h1.len(), 16, "16 hex chars (8 bytes)");
    assert!(h1.chars().all(|c| c.is_ascii_hexdigit()));
}

/// #4125: the pure derivation — no env, no `unsafe`, no isolation needed.
#[test]
fn resolve_layout_derives_paths_under_the_given_data_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let layout = super::resolve_layout_in(tmp.path());
    assert!(layout.base.starts_with(tmp.path()), "base under data dir");
    assert!(layout.base.ends_with(lockfile_hash()), "keyed by lock hash");
    assert!(layout.venv_dir.ends_with("venv"));
    assert!(layout.project_dir.ends_with("project"));
    assert_eq!(
        layout.venv_dir.join("bin").join("python"),
        layout.venv_python
    );
}

/// The env-honouring half: `resolve_layout()` must feed the override-derived
/// data dir into [`super::resolve_layout_in`].
#[test]
fn resolve_layout_places_venv_under_data_dir_and_hash() {
    // #4125: mutates TRUSTY_DATA_DIR_OVERRIDE — run alone in a child process.
    if !isolate_in_child_process(
        "bootstrap::tests::resolve_layout_places_venv_under_data_dir_and_hash",
    ) {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    with_data_override(tmp.path(), || {
        let layout = resolve_layout().unwrap();
        assert!(layout.base.starts_with(tmp.path()), "base under override");
        // The override selects trusty-search's data dir; everything below it is
        // `resolve_layout_in`'s derivation, pinned by that function's own test.
        assert_eq!(
            layout.base,
            super::resolve_layout_in(&tmp.path().join("trusty-search")).base,
            "the override must select the data dir the layout is derived under"
        );
    });
}

#[test]
fn is_ready_requires_both_sentinel_and_python() {
    let tmp = tempfile::tempdir().unwrap();
    let layout = super::resolve_layout_in(tmp.path());
    assert!(!super::is_ready(&layout), "nothing built yet");

    // Sentinel only, no python → not ready.
    std::fs::create_dir_all(&layout.base).unwrap();
    std::fs::write(layout.base.join(".ready"), lockfile_hash()).unwrap();
    assert!(
        !super::is_ready(&layout),
        "sentinel without python is not ready"
    );

    // Add a fake venv python → ready.
    write_fake_venv_python(&layout.venv_python, "#!/bin/sh\nexit 0\n");
    assert!(super::is_ready(&layout), "sentinel + python is ready");

    // Wrong hash in sentinel → not ready.
    std::fs::write(layout.base.join(".ready"), "deadbeefdeadbeef").unwrap();
    assert!(
        !super::is_ready(&layout),
        "stale hash invalidates readiness"
    );
}

#[test]
fn ensure_venv_fast_path_returns_when_ready_without_building() {
    // #4125: `ensure_venv` resolves its layout from the environment — run
    // alone in a child process.
    if !isolate_in_child_process(
        "bootstrap::tests::ensure_venv_fast_path_returns_when_ready_without_building",
    ) {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    with_data_override(tmp.path(), || {
        let layout = resolve_layout().unwrap();
        // An executable stub that exits 0, PLUS the site-packages marker dir,
        // satisfies the lightweight `verify_venv_alive` liveness recheck
        // (per-respawn path), so this genuinely hits the fast path rather than
        // falling through to a real (network-dependent) rebuild.
        write_fake_venv_python(&layout.venv_python, "#!/bin/sh\nexit 0\n");
        write_site_packages_marker(&layout);
        std::fs::write(layout.base.join(".ready"), lockfile_hash()).unwrap();
        // Should hit the fast path (no uv, no build) and return Ok.
        let got = ensure_venv().expect("fast path");
        assert_eq!(got.venv_python, layout.venv_python);
    });
}

// ── verify_venv_alive (cheap, torch-free, per-respawn liveness check) ──────
//
// #4125: these take their layout from `resolve_layout_in` rather than
// `resolve_layout()` + a `TRUSTY_DATA_DIR_OVERRIDE` mutation, so there is no
// process-global state to race over and no isolation needed.

#[test]
fn verify_venv_alive_false_when_venv_python_missing() {
    let tmp = tempfile::tempdir().unwrap();
    let layout = super::resolve_layout_in(tmp.path());
    write_site_packages_marker(&layout);
    // Nothing written at `layout.venv_python` at all.
    assert_eq!(super::verify_venv_alive(&layout), RecheckOutcome::Failed);
}

#[test]
fn verify_venv_alive_false_when_site_packages_marker_missing() {
    let tmp = tempfile::tempdir().unwrap();
    let layout = super::resolve_layout_in(tmp.path());
    // A perfectly runnable interpreter, but the package marker is absent
    // (simulates a half-deleted venv) — must fail WITHOUT ever spawning
    // python, since the marker check runs first.
    write_fake_venv_python(&layout.venv_python, "#!/bin/sh\nexit 0\n");
    assert_eq!(super::verify_venv_alive(&layout), RecheckOutcome::Failed);
}

#[test]
fn verify_venv_alive_false_when_interpreter_exits_nonzero() {
    let tmp = tempfile::tempdir().unwrap();
    let layout = super::resolve_layout_in(tmp.path());
    write_site_packages_marker(&layout);
    // Simulates a broken interpreter binary / missing shared library.
    write_fake_venv_python(&layout.venv_python, "#!/bin/sh\nexit 1\n");
    assert_eq!(super::verify_venv_alive(&layout), RecheckOutcome::Failed);
}

#[test]
fn verify_venv_alive_true_when_marker_present_and_interpreter_ok() {
    let tmp = tempfile::tempdir().unwrap();
    let layout = super::resolve_layout_in(tmp.path());
    write_site_packages_marker(&layout);
    write_fake_venv_python(&layout.venv_python, "#!/bin/sh\nexit 0\n");
    assert_eq!(super::verify_venv_alive(&layout), RecheckOutcome::Passed);
}

// ── verify_full_import_smoke (torch-importing, eager daemon-start check) ──

#[test]
fn verify_full_import_smoke_false_when_venv_python_missing() {
    let tmp = tempfile::tempdir().unwrap();
    let layout = super::resolve_layout_in(tmp.path());
    // Nothing written at `layout.venv_python` at all.
    assert_eq!(
        super::verify_full_import_smoke(&layout),
        RecheckOutcome::Failed
    );
}

#[test]
fn verify_full_import_smoke_false_when_stub_exits_nonzero() {
    let tmp = tempfile::tempdir().unwrap();
    let layout = super::resolve_layout_in(tmp.path());
    // Simulates a corrupted venv (e.g. a broken native `.so`): the
    // interpreter itself runs but the import fails.
    write_fake_venv_python(&layout.venv_python, "#!/bin/sh\nexit 1\n");
    assert_eq!(
        super::verify_full_import_smoke(&layout),
        RecheckOutcome::Failed
    );
}

#[test]
fn verify_full_import_smoke_true_when_stub_exits_zero() {
    let tmp = tempfile::tempdir().unwrap();
    let layout = super::resolve_layout_in(tmp.path());
    write_fake_venv_python(&layout.venv_python, "#!/bin/sh\nexit 0\n");
    assert_eq!(
        super::verify_full_import_smoke(&layout),
        RecheckOutcome::Passed
    );
}

// ── ensure_venv (per-respawn) vs ensure_venv_eager (daemon-start) ──────────

#[test]
fn ensure_venv_rebuilds_when_ready_sentinel_is_stale_corruption() {
    // A `.ready` sentinel + venv python that FAILS the lightweight liveness
    // recheck must not be trusted: `ensure_venv` (per-respawn path) must fall
    // through past the fast path (verified here via the `uv`-missing error it
    // surfaces once it tries to rebuild, proving the recheck actually gates
    // reuse rather than silently returning the broken venv).
    //
    // #4125: mutates TRUSTY_DATA_DIR_OVERRIDE + TRUSTY_UV_BIN — run alone in a
    // child process.
    if !isolate_in_child_process(
        "bootstrap::tests::ensure_venv_rebuilds_when_ready_sentinel_is_stale_corruption",
    ) {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    with_data_override(tmp.path(), || {
        let layout = resolve_layout().unwrap();
        write_site_packages_marker(&layout);
        write_fake_venv_python(&layout.venv_python, "#!/bin/sh\nexit 1\n");
        std::fs::write(layout.base.join(".ready"), lockfile_hash()).unwrap();

        deny_uv();
        let err = ensure_venv().expect_err("stale/corrupt venv must not be reused");
        allow_uv();
        assert!(
            err.to_string()
                .contains("does not point to an existing file")
                || format!("{err:#}").contains("does not point to an existing file"),
            "expected the rebuild attempt to surface the uv-missing error, got: {err:#}"
        );
    });
}

#[test]
fn ensure_venv_eager_fast_path_uses_full_import_recheck() {
    // `ensure_venv_eager` (daemon-start path) must accept a venv that passes
    // the lightweight liveness bar too, since the fake stub here also
    // satisfies `verify_full_import_smoke` (it ignores the `-c "import ..."`
    // args and just exits 0) — this proves the eager variant's fast path
    // wires through `verify_full_import_smoke`, not the cheap check, without
    // requiring a real torch install to prove the DIFFERENCE (see the
    // `_rebuilds_when_stale_corruption` test above for the cheap-path
    // rebuild-on-failure behaviour, which is symmetric here).
    //
    // #4125: mutates TRUSTY_DATA_DIR_OVERRIDE — run alone in a child process.
    if !isolate_in_child_process(
        "bootstrap::tests::ensure_venv_eager_fast_path_uses_full_import_recheck",
    ) {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    with_data_override(tmp.path(), || {
        let layout = resolve_layout().unwrap();
        write_fake_venv_python(&layout.venv_python, "#!/bin/sh\nexit 0\n");
        std::fs::write(layout.base.join(".ready"), lockfile_hash()).unwrap();
        // Deliberately NOT writing the site-packages marker: `ensure_venv_eager`
        // must succeed anyway, proving it does NOT go through the
        // marker-checking `verify_venv_alive` path.
        let got = ensure_venv_eager().expect("eager fast path via full import recheck");
        assert_eq!(got.venv_python, layout.venv_python);
    });
}

#[test]
fn ensure_venv_eager_rebuilds_when_full_recheck_fails() {
    // #4125: mutates TRUSTY_DATA_DIR_OVERRIDE + TRUSTY_UV_BIN — run alone in a
    // child process.
    if !isolate_in_child_process(
        "bootstrap::tests::ensure_venv_eager_rebuilds_when_full_recheck_fails",
    ) {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    with_data_override(tmp.path(), || {
        let layout = resolve_layout().unwrap();
        write_fake_venv_python(&layout.venv_python, "#!/bin/sh\nexit 1\n");
        std::fs::write(layout.base.join(".ready"), lockfile_hash()).unwrap();

        deny_uv();
        let err = ensure_venv_eager().expect_err("stale/corrupt venv must not be reused");
        allow_uv();
        assert!(
            err.to_string()
                .contains("does not point to an existing file")
                || format!("{err:#}").contains("does not point to an existing file"),
            "expected the rebuild attempt to surface the uv-missing error, got: {err:#}"
        );
    });
}

#[test]
fn locate_uv_rejects_bad_explicit_override() {
    // #4125: mutates TRUSTY_UV_BIN — run alone in a child process.
    if !isolate_in_child_process("bootstrap::tests::locate_uv_rejects_bad_explicit_override") {
        return;
    }
    deny_uv();
    let err = locate_uv().unwrap_err();
    allow_uv();
    assert!(err
        .to_string()
        .contains("does not point to an existing file"));
}

#[test]
fn materialize_project_writes_package_and_lock_skips_tests() {
    let tmp = tempfile::tempdir().unwrap();
    let dest = tmp.path().join("project");
    super::materialize_project(&dest).unwrap();
    assert!(dest.join("pyproject.toml").is_file());
    assert!(dest.join("uv.lock").is_file());
    assert!(dest
        .join("trusty_embed_sidecar")
        .join("__main__.py")
        .is_file());
    assert!(dest.join("trusty_embed_sidecar").join("model.py").is_file());
    // tests/ dir is intentionally skipped at runtime materialization.
    assert!(
        !dest.join("tests").exists(),
        "tests fixture dir must be skipped"
    );
}

// ── #4125: a timeout is a distinct outcome, never a verification failure ──

/// Why (#4125): `run_bounded_python_check` returned a bare `bool`, so "the
/// check ran out of time" and "the check ran and the venv failed it" were the
/// SAME value — the conflation that made a slow-but-intact venv look broken.
/// What: pins all three classifications at the one site that produces them —
/// a clean exit is `Passed`, a non-zero exit is `Failed`, and outliving the
/// budget is `Indeterminate`. Against the pre-fix code the last case was
/// indistinguishable from the middle one.
/// Test: this test.
#[test]
fn bounded_python_check_classifies_timeout_apart_from_failure() {
    let tmp = tempfile::tempdir().unwrap();
    let ok = tmp.path().join("ok");
    let bad = tmp.path().join("bad");
    let slow = tmp.path().join("slow");
    write_fake_venv_python(&ok, "#!/bin/sh\nexit 0\n");
    write_fake_venv_python(&bad, "#!/bin/sh\nexit 3\n");
    write_fake_venv_python(&slow, "#!/bin/sh\nsleep 30\n");

    // Asymmetric budgets on purpose: the two decided outcomes get a budget no
    // realistic scheduler delay can eat (a loaded CI box can take a surprising
    // while just to fork /bin/sh, and a flaky `Passed` here would be exactly
    // the "slow read as broken" mistake this test exists to forbid), while the
    // `sleep 30` stub is small enough to keep the test fast.
    let generous = Duration::from_secs(30);
    let tight = Duration::from_millis(300);
    assert_eq!(
        super::run_bounded_python_check(&ok, &["-c", "pass"], generous, "t"),
        RecheckOutcome::Passed
    );
    assert_eq!(
        super::run_bounded_python_check(&bad, &["-c", "pass"], generous, "t"),
        RecheckOutcome::Failed
    );
    assert_eq!(
        super::run_bounded_python_check(&slow, &["-c", "pass"], tight, "t"),
        RecheckOutcome::Indeterminate,
        "running out of time says nothing about the venv and must not be reported \
         as a failed check (#4125)"
    );
}

/// Why (#5328): the flake's real mechanism. Another test thread's `fork()`
/// can inherit the writable fd `write_fake_venv_python` briefly holds; until
/// that child execs, Linux refuses to exec the stub with ETXTBSY, which the
/// check used to report as `Failed`. A busy file says nothing about the venv.
/// What: holds the `ok` stub open for writing on a helper thread, released
/// shortly after the check starts, and asserts the check still reaches
/// `Passed`. On Linux this fails against pre-fix code; on macOS exec ignores
/// writers, so it passes either way.
/// Test: this test.
#[test]
fn bounded_python_check_waits_out_a_stub_held_open_for_writing() {
    let tmp = tempfile::tempdir().unwrap();
    let ok = tmp.path().join("ok");
    write_fake_venv_python(&ok, "#!/bin/sh\nexit 0\n");
    let writer = fs::OpenOptions::new().append(true).open(&ok).unwrap();
    let holder = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        drop(writer);
    });
    let outcome =
        super::run_bounded_python_check(&ok, &["-c", "pass"], Duration::from_secs(30), "t");
    holder.join().unwrap();
    assert_eq!(
        outcome,
        RecheckOutcome::Passed,
        "a stub busy for writing must be retried, not reported as a failed check"
    );
}

// #5328: the transient-vs-permanent spawn classification and the
// spawn-retry policy that consumes it moved to their own module
// (`spawn_retry.rs`, tested in `spawn_retry_tests.rs`) so `bootstrap.rs`
// stayed under the 500-SLOC production cap.

/// Why (#4125): a single fixed budget under variable startup load is wrong
/// again the moment the load changes, so an over-budget first attempt must buy
/// a second, larger one rather than a verdict.
///
/// #4125 follow-up (review finding 3 on PR #4771): this used to assert the
/// invocation count against a real sleeping subprocess, which made the test bet
/// that a shell stub could fork and append to a counter file inside a wall-clock
/// budget — a race that had already been widened 200 ms → 1500 ms once. What the
/// test actually asserts is ORDERING and BUDGETS, so it now drives
/// [`super::recheck_with_one_retry`] with the check injected: the count is exact
/// and no clock is involved. It also asserts strictly more than before — that
/// the retry receives the LARGER budget, not merely that a retry happened.
/// What: a check that is `Indeterminate` both times runs exactly twice, with the
/// first and retry budgets in that order, and still reports `Indeterminate`,
/// never `Failed`.
/// Test: this test.
#[test]
fn full_import_recheck_retries_once_before_reporting_indeterminate() {
    let seen: RefCell<Vec<(Duration, String)>> = RefCell::new(Vec::new());
    let first = Duration::from_secs(10);
    let retry = Duration::from_secs(60);

    let outcome = super::recheck_with_one_retry(first, retry, &|budget, label| {
        seen.borrow_mut().push((budget, label.to_string()));
        RecheckOutcome::Indeterminate
    });

    assert_eq!(
        outcome,
        RecheckOutcome::Indeterminate,
        "two exhausted budgets still prove nothing about the venv"
    );
    let seen = seen.into_inner();
    assert_eq!(
        seen.len(),
        2,
        "an over-budget first attempt must be retried exactly once"
    );
    assert_eq!(seen[0].0, first, "the first attempt gets the first budget");
    assert_eq!(
        seen[1].0, retry,
        "the retry must get the LARGER budget — retrying with the same one \
         would just move the identical cliff"
    );
    assert!(
        seen[1].1.contains("retry"),
        "the retry's log label must distinguish it, got {:?}",
        seen[1].1
    );
}

/// Why (#4125 follow-up): a decided outcome is real evidence, so spending a
/// second budget on it would be pure latency — and re-running a check that
/// already `Failed` could turn a rebuild-worthy verdict into a flapping one.
/// What: `Passed` and `Failed` are each returned after exactly one call.
/// Test: this test.
#[test]
fn full_import_recheck_does_not_retry_a_decided_outcome() {
    for decided in [RecheckOutcome::Passed, RecheckOutcome::Failed] {
        let calls = Cell::new(0usize);
        let outcome = super::recheck_with_one_retry(
            Duration::from_secs(10),
            Duration::from_secs(60),
            &|_budget, _label| {
                calls.set(calls.get() + 1);
                decided
            },
        );
        assert_eq!(outcome, decided);
        assert_eq!(calls.get(), 1, "{decided:?} is evidence — do not re-run it");
    }
}

/// Why (#4125): this is the real production shape — torch's import is starved
/// past the first budget by the daemon's own warm-boot, then completes fine
/// once given room. That venv must come back `Passed`, not be condemned.
///
/// #4125 follow-up: unlike the old version this drives a REAL bounded
/// subprocess, yet has no race. The stub the first attempt meets is `sleep 30`
/// against a 300 ms budget, which cannot finish; the stub the retry meets is
/// `exit 0` against a 30 s budget, which cannot fail to finish. Nothing depends
/// on how fast the box forks, because the seam — not a counter file written by
/// a process about to be killed — is what distinguishes the two attempts.
/// What: the venv stops being starved between the attempts; the result is
/// `Passed`. A policy that did not retry would return `Indeterminate` here.
/// Test: this test.
#[test]
fn full_import_recheck_retry_lets_a_starved_venv_prove_itself() {
    let tmp = tempfile::tempdir().unwrap();
    let python = tmp.path().join("python");
    // Attempt 1 meets a stub that cannot possibly finish inside its budget.
    write_fake_venv_python(&python, "#!/bin/sh\nsleep 30\n");

    let calls = Cell::new(0usize);
    let outcome = super::recheck_with_one_retry(
        Duration::from_millis(300),
        Duration::from_secs(30),
        &|budget, label| {
            calls.set(calls.get() + 1);
            let got = super::run_bounded_python_check(&python, &["-c", "pass"], budget, label);
            // The contention ends between the attempts — exactly the shape of
            // the daemon finishing its warm-boot restores.
            write_fake_venv_python(&python, "#!/bin/sh\nexit 0\n");
            got
        },
    );

    assert_eq!(
        outcome,
        RecheckOutcome::Passed,
        "a venv that merely needed more time must pass, not be rebuilt"
    );
    assert_eq!(calls.get(), 2);
}

/// Why (#4125 follow-up): the two tests above pin the policy and the bounded
/// check separately; this one pins that the production entry point really
/// composes them — that `verify_full_import_smoke_bounded` spends BOTH budgets
/// on the real subprocess before reporting anything.
/// What: a stub that outlives both (deliberately tight) budgets reports
/// `Indeterminate`. No invocation count is asserted here: that is the policy
/// test's job, and counting it at this level is what made the old version racy.
/// Test: this test.
#[test]
fn verify_full_import_smoke_bounded_reports_indeterminate_when_both_budgets_lapse() {
    let tmp = tempfile::tempdir().unwrap();
    let layout = super::resolve_layout_in(tmp.path());
    // `sleep 30` outlives a 300 ms budget on any machine — the outcome is fixed
    // by construction, not by scheduling luck.
    write_fake_venv_python(&layout.venv_python, "#!/bin/sh\nsleep 30\n");

    assert_eq!(
        super::verify_full_import_smoke_bounded(
            &layout,
            Duration::from_millis(300),
            Duration::from_millis(300),
        ),
        RecheckOutcome::Indeterminate,
        "two exhausted budgets still prove nothing about the venv"
    );
}

/// Why (#4125): THE defect. `ensure_venv_checked` treated a timed-out recheck
/// as proof of a broken venv and tore down a perfectly intact one; the
/// resulting needless rebuild then hard-failed on `uv` discovery and pinned the
/// daemon on the ort backend for its whole lifetime. Against the pre-fix code
/// the `Indeterminate` arm below collapses to `false`, the rebuild runs, and
/// the call returns the uv error instead of the layout.
/// What: with a `.ready` venv in place and any rebuild guaranteed to fail
/// (`TRUSTY_UV_BIN` points at nothing), asserts `Indeterminate` returns the
/// existing layout untouched while `Failed` — the outcome that IS evidence —
/// still rebuilds. Both arms are asserted so the fix cannot be "kept" by
/// trusting every outcome either.
/// Test: this test.
#[test]
fn ensure_venv_does_not_rebuild_on_an_indeterminate_recheck() {
    // #4125: mutates TRUSTY_DATA_DIR_OVERRIDE + TRUSTY_UV_BIN — run alone in a
    // child process. Review finding 2 on PR #4771 named this test specifically;
    // `#[serial]` was NOT used, because it excludes only other `#[serial]`
    // tests and would have made the race quieter rather than absent (#4213,
    // #3954).
    if !isolate_in_child_process(
        "bootstrap::tests::ensure_venv_does_not_rebuild_on_an_indeterminate_recheck",
    ) {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    with_data_override(tmp.path(), || {
        let layout = resolve_layout().unwrap();
        write_fake_venv_python(&layout.venv_python, "#!/bin/sh\nexit 0\n");
        write_site_packages_marker(&layout);
        std::fs::write(layout.base.join(".ready"), lockfile_hash()).unwrap();

        // Any rebuild attempt must fail loudly rather than start a real ~3 GB
        // torch download.
        deny_uv();

        let indeterminate =
            super::ensure_venv_verified(&|_| RecheckOutcome::Indeterminate).map(|l| l.venv_python);
        let failed = super::ensure_venv_verified(&|_| RecheckOutcome::Failed);

        allow_uv();

        assert_eq!(
            indeterminate.as_deref().ok(),
            Some(layout.venv_python.as_path()),
            "a timed-out recheck must reuse the `.ready` venv, not rebuild it (#4125)"
        );
        let err = failed.expect_err("a FAILED recheck is real evidence and must still rebuild");
        assert!(
            format!("{err:#}").contains("does not point to an existing file"),
            "expected the rebuild attempt to surface the uv-missing error, got: {err:#}"
        );
    });
}

/// Plant a cached uv (0755) under the data-dir override `data` whose
/// `uv.sha256` records the digest of other bytes. Literal paths on purpose:
/// this helper compiles on the pre-#9468 base for the red proof.
fn plant_tampered_cached_uv(data: &Path) -> PathBuf {
    let uv = data.join("trusty-search/py-embedder/uv/0.12.23/uv");
    write_fake_venv_python(&uv, "#!/bin/sh\n");
    let digest = hex::encode(Sha256::digest(b"bytes an install never wrote"));
    fs::write(uv.with_file_name("uv.sha256"), format!("{digest}  uv\n")).unwrap();
    uv
}

#[test]
fn locate_uv_refuses_a_tampered_cached_uv() {
    // #9468: mutates PATH, HOME, TRUSTY_DATA_DIR_OVERRIDE — run alone.
    if !isolate_in_child_process("bootstrap::tests::locate_uv_refuses_a_tampered_cached_uv") {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let cached = plant_tampered_cached_uv(tmp.path());
    // Empty PATH and HOME: only a system-dir uv can still be found, and it wins.
    unsafe { std::env::set_var("PATH", tmp.path().join("empty-path")) };
    unsafe { std::env::set_var("HOME", tmp.path().join("home")) };
    // #9966: locate_uv never fetches; the opt-out keeps a regression offline too.
    unsafe { std::env::set_var("TRUSTY_UV_FETCH", "0") };
    let host = trusty_common::bin_resolve::resolve_binary("uv");
    match (with_data_override(tmp.path(), locate_uv), host) {
        (found, Some(host)) => assert_eq!(found.unwrap(), host, "installed uv wins"),
        (Ok(found), None) => panic!("a tampered cached uv was returned: {}", found.display()),
        (Err(e), None) => assert!(
            format!("{e:#}").contains(&format!("cached uv {} is not usable", cached.display())),
            "the error must name the refused cached uv, got: {e:#}"
        ),
    }
}

/// Why (#9966): `build_venv` must reach the fetch-aware uv lookup, and the
/// one opt-out must fail loudly. On the B1 base the build's error said the
/// fetch was "not yet available" and never named `TRUSTY_UV_FETCH`.
/// What: no uv anywhere, `TRUSTY_UV_FETCH=0`, and a `.ready` venv whose
/// recheck fails; the rebuild must fail naming both variables, with no uv
/// cache dir created. A host uv in a system dir wins and is reported instead.
/// Test: this test.
#[test]
fn a_build_with_no_uv_and_the_fetch_off_names_both_variables() {
    // #9966: mutates PATH, HOME, TRUSTY_UV_FETCH, TRUSTY_DATA_DIR_OVERRIDE.
    if !isolate_in_child_process(
        "bootstrap::tests::a_build_with_no_uv_and_the_fetch_off_names_both_variables",
    ) {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var("PATH", tmp.path().join("empty-path")) };
    unsafe { std::env::set_var("HOME", tmp.path().join("home")) };
    unsafe { std::env::remove_var("TRUSTY_UV_BIN") };
    unsafe { std::env::set_var("TRUSTY_UV_FETCH", "0") };
    if let Some(host) = trusty_common::bin_resolve::resolve_binary("uv") {
        eprintln!(
            "SKIP: a system-dir uv at {} wins; nothing to prove",
            host.display()
        );
        return;
    }
    with_data_override(tmp.path(), || {
        let layout = resolve_layout().unwrap();
        write_fake_venv_python(&layout.venv_python, "#!/bin/sh\nexit 1\n");
        fs::write(layout.base.join(".ready"), lockfile_hash()).unwrap();
        let err = format!("{:#}", ensure_venv().expect_err("no uv and no fetch"));
        assert!(err.contains("TRUSTY_UV_FETCH=0"), "{err}");
        assert!(err.contains("TRUSTY_UV_BIN"), "{err}");
        let uv_dir = layout.base.parent().unwrap().join("uv");
        assert!(!uv_dir.exists(), "the opt-out must not touch the uv cache");
    });
}

/// Why (#9966): `locate_uv` backs the read-only `trusty-search doctor`, which
/// must never download, write the uv cache, or block on the network. B2 had
/// routed it through the fetch.
/// What: no uv anywhere, `TRUSTY_UV_FETCH` unset (fetch on), and every proxy
/// variable aimed at a closed local port so a regressed fetch fails fast
/// instead of downloading. `locate_uv` must fail without creating the uv
/// cache dir, and its error must say the bootstrap would fetch, not that a
/// fetch failed. A host uv in a system dir wins and the test skips.
/// Test: this test.
#[test]
fn locate_uv_with_no_uv_and_the_fetch_on_never_fetches() {
    // #9966: mutates PATH, HOME, proxy vars, TRUSTY_UV_*, TRUSTY_DATA_DIR_OVERRIDE.
    if !isolate_in_child_process(
        "bootstrap::tests::locate_uv_with_no_uv_and_the_fetch_on_never_fetches",
    ) {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var("PATH", tmp.path().join("empty-path")) };
    unsafe { std::env::set_var("HOME", tmp.path().join("home")) };
    unsafe { std::env::remove_var("TRUSTY_UV_BIN") };
    unsafe { std::env::remove_var("TRUSTY_UV_FETCH") };
    for var in ["NO_PROXY", "no_proxy"] {
        unsafe { std::env::remove_var(var) };
    }
    for var in ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"] {
        unsafe { std::env::set_var(var, "http://127.0.0.1:9") };
    }
    if let Some(host) = trusty_common::bin_resolve::resolve_binary("uv") {
        eprintln!(
            "SKIP: a system-dir uv at {} wins; nothing to prove",
            host.display()
        );
        return;
    }
    let err = format!(
        "{:#}",
        with_data_override(tmp.path(), locate_uv).expect_err("no uv is installed or cached")
    );
    let uv_dir = tmp.path().join("trusty-search/py-embedder/uv");
    assert!(
        !uv_dir.exists(),
        "locate_uv must not fetch or touch the uv cache; {} exists ({err})",
        uv_dir.display()
    );
    assert!(err.contains("not installed"), "{err}");
    assert!(
        err.contains("0.12.23") && err.contains("TRUSTY_UV_FETCH=0"),
        "{err}"
    );
    assert!(!err.contains("failed"), "no fetch was tried: {err}");
}

/// #9971: a uv step's process failure reaches the caller as a typed error.
/// `/bin/sh` stands in for uv, so no freshly written file is exec'd: a stalled
/// step is a transient `Timeout`, a failed local step a permanent
/// `StepFailed`, and a failed `pip sync` (sh runs `./pip`) a download failure
/// whose kind follows the free space.
/// Test: this test.
#[cfg(unix)]
#[test]
fn uv_step_failures_are_typed_for_the_retry_decision() {
    use crate::venv_error::{failure_kind, FailureKind};
    let tmp = tempfile::tempdir().unwrap();
    let sh = Path::new("/bin/sh");
    let run = |args: &[&str], timeout| {
        super::run_with_timeout(sh, args, tmp.path(), tmp.path(), timeout).unwrap_err()
    };
    let generous = Duration::from_secs(30);

    let stalled = run(&["-c", "sleep 30"], Duration::from_millis(300));
    assert!(
        matches!(
            stalled.downcast_ref::<VenvBuildError>(),
            Some(VenvBuildError::Timeout { .. })
        ),
        "{stalled:#}"
    );
    assert_eq!(failure_kind(&stalled), FailureKind::Transient);

    let local = run(&["-c", "exit 3"], generous);
    assert!(
        matches!(
            local.downcast_ref::<VenvBuildError>(),
            Some(VenvBuildError::StepFailed { .. })
        ),
        "{local:#}"
    );
    assert_eq!(failure_kind(&local), FailureKind::Permanent);

    fs::write(tmp.path().join("pip"), "exit 4\n").unwrap();
    let download = run(&["pip", "sync"], generous);
    let free = fs4::available_space(tmp.path()).unwrap();
    let want = if free < REQUIRED_FREE_BYTES {
        FailureKind::Permanent
    } else {
        FailureKind::Transient
    };
    assert_eq!(failure_kind(&download), want, "{download:#}");
}

/// #9971 regression: a build that follows a failed, not-ready build runs over
/// the venv dir that attempt left. `/bin/sh` stands in for uv and runs the
/// fake step scripts in the project dir. The fake `uv venv` exits 2 when the
/// dir exists, as real uv does; `uv pip sync` fails while `net-down` exists.
/// Attempt 1 fails at the sync after creating the venv, attempt 2 must
/// finish and write `.ready`.
/// Test: this test.
#[cfg(unix)]
#[test]
fn a_build_after_a_failed_sync_starts_over_the_partial_venv() {
    use crate::venv_error::{failure_kind, FailureKind};
    let tmp = tempfile::tempdir().unwrap();
    let layout = resolve_layout_in(tmp.path());
    let net_down = tmp.path().join("net-down");
    fs::write(&net_down, "").unwrap();
    let steps = [
        ("python", "exit 0\n".to_owned()),
        (
            "venv",
            r#"if [ -e "$1" ]; then echo "error: A virtual environment already exists at $1" >&2; exit 2; fi
mkdir -p "$1/bin" && printf '#!/bin/sh\nexit 0\n' > "$1/bin/python" && chmod 755 "$1/bin/python"
"#
            .to_owned(),
        ),
        ("export", "exit 0\n".to_owned()),
        (
            "pip",
            format!("if [ -e '{}' ]; then exit 1; fi\n", net_down.display()),
        ),
    ];
    fs::create_dir_all(&layout.project_dir).unwrap();
    for (name, body) in &steps {
        fs::write(layout.project_dir.join(name), body).unwrap();
    }
    let sh = Path::new("/bin/sh");

    let first = super::build_venv_with(&layout, sh).expect_err("the sync is down");
    assert!(
        format!("{first:#}").contains("uv pip sync"),
        "attempt 1 fails at the sync: {first:#}"
    );
    let free = fs4::available_space(tmp.path()).unwrap();
    if free >= REQUIRED_FREE_BYTES {
        assert_eq!(failure_kind(&first), FailureKind::Transient, "{first:#}");
    }
    assert!(layout.venv_python.is_file(), "attempt 1 left its venv");
    assert!(!layout.ready_sentinel().exists());

    fs::remove_file(&net_down).unwrap();
    super::build_venv_with(&layout, sh).expect("attempt 2 starts over the partial venv");
    assert!(is_ready(&layout), "attempt 2 wrote .ready");
}

/// #9971: the pre-`uv venv` clear never touches a venv marked `.ready`, and
/// on a not-ready venv removes only the venv dir.
/// Test: this test.
#[test]
fn clear_unready_venv_spares_a_ready_venv_and_its_siblings() {
    let tmp = tempfile::tempdir().unwrap();
    let layout = resolve_layout_in(tmp.path());
    fs::create_dir_all(layout.venv_dir.join("bin")).unwrap();
    fs::write(&layout.venv_python, "").unwrap();
    fs::create_dir_all(&layout.project_dir).unwrap();
    fs::write(layout.project_dir.join("keep"), "").unwrap();
    fs::write(layout.ready_sentinel(), lockfile_hash()).unwrap();

    super::clear_unready_venv(&layout).unwrap();
    assert!(
        layout.venv_python.is_file(),
        "a ready venv is never cleared"
    );

    fs::remove_file(layout.ready_sentinel()).unwrap();
    super::clear_unready_venv(&layout).unwrap();
    assert!(!layout.venv_dir.exists(), "the unfinished venv is removed");
    assert!(layout.project_dir.join("keep").is_file());
    assert!(layout.base.is_dir());
    super::clear_unready_venv(&layout).expect("no venv dir is a no-op");
}

/// #9971 regression: the smoke test's network exit (the model download
/// failed on the network) is transient while disk space remains; any other
/// failing exit stays permanent.
/// Test: this test.
#[cfg(unix)]
#[test]
fn a_smoke_test_network_exit_is_transient_and_other_exits_permanent() {
    use crate::venv_error::{failure_kind, FailureKind};
    let tmp = tempfile::tempdir().unwrap();
    let layout = resolve_layout_in(tmp.path());
    fs::create_dir_all(&layout.project_dir).unwrap();

    write_fake_venv_python(&layout.venv_python, "#!/bin/sh\nexit \"$3\"\n");
    let net = super::smoke_test(&layout).expect_err("network exit");
    let free = fs4::available_space(&layout.project_dir).unwrap();
    let want = if free < REQUIRED_FREE_BYTES {
        FailureKind::Permanent
    } else {
        FailureKind::Transient
    };
    assert_eq!(failure_kind(&net), want, "{net:#}");
    assert!(net.downcast_ref::<VenvBuildError>().is_some(), "{net:#}");

    fs::remove_file(&layout.venv_python).unwrap();
    write_fake_venv_python(&layout.venv_python, "#!/bin/sh\nexit 1\n");
    let other = super::smoke_test(&layout).expect_err("import error");
    assert_eq!(failure_kind(&other), FailureKind::Permanent, "{other:#}");
    assert!(
        other.to_string().contains("py-embedder smoke test failed"),
        "{other:#}"
    );
}

// ── #12923: a ready venv must still run the binary's own Python sources ────

/// The stale `model.py` a pre-fix install kept: the #12387 clamp at 512.
const STALE_MODEL_PY: &str = "MPS_BATCH_CLAMP = 512  # stale copy from an older binary\n";

/// Assert every embedded (non-`tests/`) source file under `dir` sits at the
/// same relative path below `dest` with byte-identical content.
fn assert_project_matches_embedded(dir: &Dir<'_>, dest: &Path) {
    for file in dir.files() {
        let on_disk = dest.join(file.path());
        let got = fs::read(&on_disk)
            .unwrap_or_else(|e| panic!("read materialized {}: {e}", on_disk.display()));
        assert!(
            got == file.contents(),
            "{} differs from the source embedded in this binary (#12923)",
            on_disk.display()
        );
    }
    for sub in dir.dirs() {
        if sub.path().file_name().is_some_and(|n| n == "tests") {
            continue;
        }
        assert_project_matches_embedded(sub, dest);
    }
}

/// Build a `.ready` layout under the current override whose `project/` holds
/// an older `model.py`, plus a venv marker file a rebuild would remove.
fn plant_ready_layout_with_stale_project() -> VenvLayout {
    let layout = resolve_layout().unwrap();
    write_fake_venv_python(&layout.venv_python, "#!/bin/sh\nexit 0\n");
    write_site_packages_marker(&layout);
    super::materialize_project(&layout.project_dir).unwrap();
    let model = layout
        .project_dir
        .join("trusty_embed_sidecar")
        .join("model.py");
    fs::write(&model, STALE_MODEL_PY).unwrap();
    fs::write(
        layout.venv_dir.join("untouched"),
        "venv from the first build",
    )
    .unwrap();
    fs::write(layout.base.join(".ready"), lockfile_hash()).unwrap();
    layout
}

/// Run `ensure` over a stale-project ready layout with uv denied, and assert
/// the sources were refreshed while the venv was reused untouched.
fn assert_stale_project_refreshed_without_rebuild(ensure: fn() -> Result<VenvLayout>) {
    let tmp = tempfile::tempdir().unwrap();
    with_data_override(tmp.path(), || {
        let layout = plant_ready_layout_with_stale_project();
        // A venv rebuild would need uv; denying it turns "entered the build
        // path" into an error instead of a multi-GB download.
        deny_uv();
        let got = ensure();
        allow_uv();
        let got = got.expect("a source-only refresh must not enter the venv build (#12923)");
        assert_eq!(got.project_dir, layout.project_dir);
        assert_project_matches_embedded(&PY_PROJECT, &got.project_dir);
        assert_eq!(
            fs::read_to_string(layout.base.join(".ready")).unwrap(),
            lockfile_hash(),
            "the `.ready` sentinel must be left as the first build wrote it"
        );
        assert!(
            layout.venv_dir.join("untouched").is_file(),
            "the venv must be reused, not rebuilt, on a source-only refresh"
        );
    });
}

/// Why (#12923): `project/` was written only by the venv build, so a ready
/// venv kept running the sidecar sources of whichever binary built it; the
/// #12387 clamp fix never reached an upgraded install.
/// What: a `.ready` layout with an older `model.py` goes through
/// `ensure_venv` (the per-respawn path) with uv denied; the call must return
/// ready, `project/` must equal the embedded sources, and the venv and
/// `.ready` must be untouched.
/// Test: this test.
#[test]
fn ensure_venv_refreshes_a_stale_project_without_rebuilding_the_venv() {
    // Mutates TRUSTY_DATA_DIR_OVERRIDE + TRUSTY_UV_BIN — run alone (#4125).
    if !isolate_in_child_process(
        "bootstrap::tests::ensure_venv_refreshes_a_stale_project_without_rebuilding_the_venv",
    ) {
        return;
    }
    assert_stale_project_refreshed_without_rebuild(ensure_venv);
}

/// Why (#12923): trusty-search's daemon reaches the venv through
/// `ensure_venv_eager` at start, so that path must refresh the sources too.
/// What: as `ensure_venv_refreshes_a_stale_project_without_rebuilding_the_venv`,
/// through the full-import recheck.
/// Test: this test.
#[test]
fn ensure_venv_eager_refreshes_a_stale_project_without_rebuilding_the_venv() {
    // Mutates TRUSTY_DATA_DIR_OVERRIDE + TRUSTY_UV_BIN — run alone (#4125).
    if !isolate_in_child_process(
        "bootstrap::tests::ensure_venv_eager_refreshes_a_stale_project_without_rebuilding_the_venv",
    ) {
        return;
    }
    assert_stale_project_refreshed_without_rebuild(ensure_venv_eager);
}

/// The stale `model.py` the planted layout holds, as bytes on disk.
fn stale_model_on_disk(layout: &VenvLayout) -> String {
    fs::read_to_string(
        layout
            .project_dir
            .join("trusty_embed_sidecar")
            .join("model.py"),
    )
    .unwrap()
}

/// Why (#12923, Fail-Open Check): a swap that cannot write must not hand back
/// the stale copy as ready — that is the defect itself, made silent.
/// What: a stale-project ready layout gets a pre-made `.bootstrap.lock` file
/// (so the flock is taken) and a read-only base dir (so `.project.staging`
/// cannot be created). `ensure_venv` must fail with the project-sync error
/// naming `.project.staging`, not a lock or uv error, and leave the old tree
/// in place. Skipped when a write probe into the read-only base succeeds
/// (root ignores mode bits); `ensure_venv_errors_when_the_refresh_lock_cannot_be_taken`
/// covers that case.
/// Test: this test.
#[cfg(unix)]
#[test]
fn ensure_venv_errors_when_the_project_swap_cannot_write() {
    // Mutates TRUSTY_DATA_DIR_OVERRIDE + TRUSTY_UV_BIN — run alone (#4125).
    if !isolate_in_child_process(
        "bootstrap::tests::ensure_venv_errors_when_the_project_swap_cannot_write",
    ) {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    with_data_override(tmp.path(), || {
        let layout = plant_ready_layout_with_stale_project();
        // An existing lock file opens for write inside a read-only dir, so
        // the refresh gets past the flock and fails in the swap itself.
        fs::write(layout.base.join(".bootstrap.lock"), b"").unwrap();
        chmod_dir(&layout.base, 0o555);
        let probe = layout.base.join(".write-probe");
        if fs::write(&probe, b"probe").is_ok() {
            let _ = fs::remove_file(&probe);
            chmod_dir(&layout.base, 0o755);
            eprintln!(
                "skipping ensure_venv_errors_when_the_project_swap_cannot_write: \
                 mode bits are not enforced for this user (root)"
            );
            return;
        }

        deny_uv();
        let got = ensure_venv();
        allow_uv();
        // Restore before asserting, so the tempdir can be removed.
        chmod_dir(&layout.base, 0o755);

        let err = got.expect_err("a swap that cannot write must be an error (#12923)");
        let msg = format!("{err:#}");
        assert!(
            msg.contains("py-embedder project:") && msg.contains(".project.staging"),
            "the error must come from the project swap's staging step: {msg}"
        );
        assert!(
            !msg.contains("bootstrap lock") && !msg.contains("does not point to an existing file"),
            "a lock or uv error must not satisfy this test: {msg}"
        );
        assert_eq!(
            stale_model_on_disk(&layout),
            STALE_MODEL_PY,
            "a failed swap must leave the old tree whole, not a partial one"
        );
    });
}

/// Why (#12923, Fail-Open Check): the refresh must fail closed for every
/// user, root included, which mode bits cannot show.
/// What: a stale-project ready layout whose `.bootstrap.lock` is a directory
/// (opening it for write fails for root too). `ensure_venv` must return the
/// lock error rather than the stale layout, and `project/` stays as it was.
/// Runs unconditionally.
/// Test: this test.
#[test]
fn ensure_venv_errors_when_the_refresh_lock_cannot_be_taken() {
    // Mutates TRUSTY_DATA_DIR_OVERRIDE + TRUSTY_UV_BIN — run alone (#4125).
    if !isolate_in_child_process(
        "bootstrap::tests::ensure_venv_errors_when_the_refresh_lock_cannot_be_taken",
    ) {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    with_data_override(tmp.path(), || {
        let layout = plant_ready_layout_with_stale_project();
        fs::create_dir_all(layout.base.join(".bootstrap.lock")).unwrap();

        deny_uv();
        let got = ensure_venv();
        allow_uv();

        let err = got.expect_err("an unrefreshable stale project must be an error (#12923)");
        let msg = format!("{err:#}");
        assert!(
            msg.contains("bootstrap lock") && !msg.contains("does not point to an existing file"),
            "the error must come from the refresh's lock, not a venv rebuild: {msg}"
        );
        assert_eq!(stale_model_on_disk(&layout), STALE_MODEL_PY);
    });
}

/// Set `mode` on the directory `path` alone.
#[cfg(unix)]
fn chmod_dir(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}
