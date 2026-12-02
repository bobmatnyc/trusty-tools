//! Unit tests for the `tm doctor` `summarizer` row (#12263).
//!
//! Why: the verdict must not depend on which developer's PATH runs the suite,
//! so every case injects its resolver; the present case runs a real stub
//! binary to prove the bounded `--version` probe end to end.
//! What: the present row carries the stub's version and converter, the
//! missing row and the missing-converter row warn with the install command,
//! and a hanging binary cannot hold the row open or outlive it.
//! Test: this is the test file.

use std::time::{Duration, Instant};

use super::*;

/// Write an executable `trusty-summarizer` stub with `body` into a fresh dir.
///
/// #10248: the shared writer leaves no write fd a sibling test's fork could
/// inherit, so the exec cannot fail with ETXTBSY.
fn stub_summarizer(body: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join(SUMMARIZER_BIN);
    trusty_common::exec_stub::write_executable(&path, body).expect("write stub summarizer");
    (dir, path)
}

/// A stub answering `--version` with `trusty-summarizer 0.2.0` and `worker`
/// with `worker_line`, exiting `worker_exit`.
fn stub_with_worker(worker_line: &str, worker_exit: u8) -> (tempfile::TempDir, PathBuf) {
    stub_summarizer(&format!(
        "#!/bin/sh\ncase \"$1\" in\n--version) echo 'trusty-summarizer 0.2.0' ;;\n\
         worker) echo '{worker_line}'; exit {worker_exit} ;;\nesac\n"
    ))
}

/// Why: acceptance criterion 1 — a binary on PATH reports present with the
/// version it prints and, #12470, the converter its `worker` probe found.
/// What: the resolver finds a stub that prints `trusty-summarizer 0.2.0` and
/// a `worker` line with `status: ok`; the real bounded probes run it.
/// Test: this is the test.
#[test]
fn summarizer_present_reports_its_version() {
    let (_dir, stub) = stub_with_worker(
        r#"{"status":"ok","worker":"/opt/t/trusty-summarizer-convert"}"#,
        0,
    );
    let resolved = stub.clone();
    let check = build_summarizer_check(
        &move |name| {
            assert_eq!(name, "trusty-summarizer", "resolved the wrong binary");
            Some(resolved.clone())
        },
        &probe_summarizer_version,
        &probe_summarizer_worker,
    );
    assert_eq!(check.name, "summarizer");
    assert_eq!(check.status, CheckStatus::Ok, "{}", check.message);
    assert!(
        check.message.contains("trusty-summarizer 0.2.0"),
        "message must carry the printed version: {}",
        check.message
    );
    assert!(
        check.message.contains(&stub.display().to_string()),
        "message must name the resolved path: {}",
        check.message
    );
    assert!(
        check.message.contains("/opt/t/trusty-summarizer-convert"),
        "message must name the converter: {}",
        check.message
    );
}

/// Why (#12470): a CLI without its converter reported present, so a host
/// that cannot read PDF or Office files looked healthy.
/// What: the stub's `worker` answers `worker_missing` and exits 2, as the real
/// CLI does; the real probes run it. Asserts `Warn` naming the converter, the
/// error kind and the install command.
/// Test: this is the test.
#[test]
fn a_summarizer_without_its_converter_warns_with_the_install_command() {
    let (_dir, stub) =
        stub_with_worker(r#"{"status":"error","error":{"kind":"worker_missing"}}"#, 2);
    let check = build_summarizer_check(
        &move |_| Some(stub.clone()),
        &probe_summarizer_version,
        &probe_summarizer_worker,
    );
    assert_eq!(check.name, "summarizer");
    assert_eq!(check.status, CheckStatus::Warn, "{}", check.message);
    for needle in [
        "trusty-summarizer 0.2.0",
        CONVERTER_BIN,
        "worker_missing",
        SUMMARIZER_REMEDIATION,
    ] {
        assert!(
            check.message.contains(needle),
            "no {needle:?}: {}",
            check.message
        );
    }
}

/// Why: acceptance criterion 2 — an absent binary is a warning with the fix,
/// never a failure.
/// What: the resolver finds nothing; the probe must not run.
/// Test: this is the test.
#[test]
fn summarizer_missing_warns_with_the_install_command() {
    let check = build_summarizer_check(
        &|_| None,
        &|_| panic!("must not probe a binary that is absent"),
        &|_| panic!("must not probe a binary that is absent"),
    );
    assert_eq!(check.name, "summarizer");
    assert_eq!(check.status, CheckStatus::Warn, "{}", check.message);
    assert!(
        check.message.contains(SUMMARIZER_REMEDIATION),
        "message must carry the fix: {}",
        check.message
    );
    assert!(
        check.message.contains("tctl install trusty-summarizer"),
        "the fix must name the install command: {}",
        check.message
    );
}

/// Why: a wedged binary must not hang `tm doctor`.
/// What: the stub sleeps far past the version probe's bound but answers
/// `worker`; the row still answers `Ok` (present) within a margin of
/// [`SUMMARIZER_VERSION_TIMEOUT`].
/// Test: this is the test.
#[test]
fn a_summarizer_that_hangs_on_version_is_bounded() {
    let (_dir, stub) = stub_summarizer(
        "#!/bin/sh\n[ \"$1\" = worker ] && { echo '{\"status\":\"ok\",\"worker\":\"/w\"}'; exit 0; }\nexec sleep 10\n",
    );
    let started = Instant::now();
    let check = build_summarizer_check(
        &move |_| Some(stub.clone()),
        &probe_summarizer_version,
        &probe_summarizer_worker,
    );
    let elapsed = started.elapsed();
    assert!(
        elapsed < SUMMARIZER_VERSION_TIMEOUT + Duration::from_secs(5),
        "the version probe was not bounded: {elapsed:?}"
    );
    assert_eq!(check.status, CheckStatus::Ok, "{}", check.message);
    assert!(
        check.message.contains("version probe did not answer"),
        "{}",
        check.message
    );
}

/// Why: a cap that only stops the wait leaked one `trusty-summarizer` and one
/// waiter thread per `tm doctor` call (#12263 critic round 1).
/// What: the stub records its pid, then `exec`s a long sleep under that pid.
/// Once the probe returns, `kill(pid, 0)` must report the pid gone: killed AND
/// reaped, since an unreaped zombie still answers `kill(pid, 0)`.
/// Test: this is the test.
#[cfg(unix)]
#[test]
fn a_timed_out_version_probe_leaves_no_process_behind() {
    let (_dir, stub) = stub_summarizer("#!/bin/sh\necho $$ > \"$0.pid\"\nexec sleep 30\n");
    let pidfile = stub.with_extension("pid");
    assert_eq!(
        probe_summarizer_version(&stub),
        None,
        "a hung probe must answer None"
    );
    let pid: i32 = std::fs::read_to_string(&pidfile)
        .expect("the stub must have recorded its pid")
        .trim()
        .parse()
        .expect("a pid");
    // SAFETY: signal 0 sends nothing; it only probes whether `pid` exists.
    let alive = unsafe { libc::kill(pid, 0) } == 0;
    if alive {
        // Never leave the 30-second sleep behind, whatever the verdict.
        // SAFETY: `pid` names the stub this test itself started.
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
    assert!(
        !alive,
        "the timed-out probe left pid {pid} running or unreaped"
    );
}
