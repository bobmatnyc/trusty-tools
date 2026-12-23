//! `trusty-memory upgrade --check` when crates.io cannot be reached (#12480).
//!
//! Why: the command printed "already up to date" and exited 0 when the
//! crates.io lookup failed, because a failed lookup and "no newer version"
//! were the same `None`.
//! What: runs the real binary with every HTTPS request routed through a
//! proxy on a loopback port nothing listens on, so the lookup fails
//! hermetically, and requires a non-zero exit, "could not check" on stderr,
//! and no "up to date".
//! Test: `upgrade_check_fails_loudly_when_crates_io_is_unreachable`.

use std::process::Command;

/// A loopback `http://` address with nothing listening on it.
fn dead_proxy() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    drop(listener);
    format!("http://{addr}")
}

/// Why (#12480): a failed lookup reported "up to date" with exit 0.
/// What: see the module doc.
/// Test: This is the test.
#[test]
fn upgrade_check_fails_loudly_when_crates_io_is_unreachable() {
    let home = tempfile::tempdir().expect("temp home");
    let proxy = dead_proxy();
    let out = Command::new(env!("CARGO_BIN_EXE_trusty-memory"))
        .args(["upgrade", "--check"])
        .current_dir(home.path())
        .env("HOME", home.path())
        .env("TRUSTY_DATA_DIR_OVERRIDE", home.path())
        .env("TRUSTY_NO_UPDATE_CHECK", "1")
        .env("HTTPS_PROXY", &proxy)
        .env("https_proxy", &proxy)
        .env("ALL_PROXY", &proxy)
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .output()
        .expect("spawn trusty-memory upgrade --check");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "a failed lookup must exit non-zero; stderr:\n{stderr}"
    );
    assert!(stderr.contains("could not check"), "stderr:\n{stderr}");
    assert!(!stderr.contains("up to date"), "stderr:\n{stderr}");
}
