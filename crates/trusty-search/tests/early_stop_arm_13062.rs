//! `early_stop::arm` installs its stop handlers before it returns (#13062).
//!
//! Why: `arm` used to register SIGTERM only when its spawned task was first
//! polled. A SIGTERM in between hit the default action and killed the process
//! with wait status 15 (CI run 48581080654, shard 7).
//! What: its own test binary, because the test raises SIGTERM at the whole
//! process and leaves tokio's handler installed. No other test shares it.
//! Test: `cargo test -p trusty-search --test early_stop_arm_13062`.

#![cfg(unix)]

use std::time::Duration;

use trusty_search::service::early_stop;

/// Why: the handler must exist the moment `arm` returns, with no await or
/// yield after it. Before #13062 this binary died on SIGTERM (status 15): on
/// a current-thread runtime the spawned task cannot run before `raise`, so no
/// handler was installed when the signal arrived.
/// What: arm, raise SIGTERM at once, then the latch must resolve.
/// Test: itself.
#[tokio::test(flavor = "current_thread")]
async fn arm_registers_stop_handlers_before_it_returns() {
    early_stop::arm();
    // SAFETY: `raise` takes a valid signal number; SIGTERM is one.
    let rc = unsafe { libc::raise(libc::SIGTERM) };
    assert_eq!(rc, 0, "raise(SIGTERM) failed");
    tokio::time::timeout(Duration::from_secs(10), early_stop::wait())
        .await
        .expect("a SIGTERM raised right after arm() must set the latch");
}
