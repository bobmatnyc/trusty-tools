//! #11175: the `SessionEnd` gate reads the panes on the session's own tmux
//! server. A fake tmux answers a live `claude` pane only on the workspace
//! server; no real tmux runs.

use super::{SessionEndPane, session_end_pane};
use crate::core::tmux_server::PROBE_BUDGET;
use crate::daemon::orphan_gc::AlwaysIdleProbe;

/// The argument a readiness call passes; every fake answers it with exit 0
/// and nothing else.
const READY_ARG: &str = "--fake-tmux-ready";

/// #12427: a listing budget for a test that proves routing, not timing; it
/// only turns a fake that never answers into a failure.
const UNTIMED_BUDGET: std::time::Duration = std::time::Duration::from_secs(60);

/// Run the fake tmux once with [`READY_ARG`] and wait for it to exit.
///
/// Why (#12427): the gate's listing is bounded by [`PROBE_BUDGET`]. Under
/// load, the first exec of a freshly written script took longer than that,
/// so the gate abandoned a listing the fake had not yet answered.
/// What: blocks on the script's own exit, so the timed call that follows
/// runs an executable that has already run once.
fn wait_until_exec_ready(bin: &std::path::Path) {
    let status = std::process::Command::new(bin)
        .arg(READY_ARG)
        .status()
        .expect("fake tmux readiness call");
    assert!(status.success(), "fake tmux readiness call: {status}");
}

/// A fake tmux that lists one `claude` pane of `tm-proj` only when called
/// with `-L tm-ws-proj-abc`, and no pane on any other server. It answers
/// [`READY_ARG`] with no output, as it answers every other argv.
fn fake_tmux() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let bin = dir.path().join("fake-tmux");
    let script = "#!/bin/sh\n\
        if [ \"$1\" = \"-L\" ] && [ \"$2\" = \"tm-ws-proj-abc\" ]; then\n\
        printf 'tm-proj\\tclaude\\t4242\\t%%1\\t/tmp\\n'\n\
        fi\n";
    trusty_common::exec_stub::write_executable(&bin, script).expect("fake tmux");
    (dir, bin)
}

/// Why (#11175): a live PM on its workspace server was marked Stopped on
/// `SessionEnd` because the gate listed the default server's panes only.
/// Test: itself.
#[serial_test::serial]
#[tokio::test]
async fn the_session_end_gate_reads_the_workspace_server_11175() {
    let (_dir, bin) = fake_tmux();
    let socket_dir = crate::core::tmux_server::ambient_socket_dir();
    let socket = socket_dir.join("tm-ws-proj-abc");
    // #12427: this test proves which server the gate lists, not its timing,
    // so the workspace listing runs under a budget no loaded host reaches.
    let (on_server, on_default) = crate::core::tmux::with_tmux_binary(bin, async {
        (
            super::session_end_pane_in(
                "tm-proj",
                Some(&socket),
                &socket_dir,
                &AlwaysIdleProbe,
                UNTIMED_BUDGET,
            ),
            session_end_pane("tm-proj", None, &AlwaysIdleProbe),
        )
    })
    .await;
    assert!(
        on_server == SessionEndPane::Running && on_server.defers(),
        "a live pane on the workspace server must defer the stop"
    );
    assert!(
        on_default == SessionEndPane::NotSeen && !on_default.defers(),
        "the default server holds no pane, so the stop proceeds"
    );
}

/// A fake tmux that appends its argv to `argv.log`, then runs `body`. A
/// [`READY_ARG`] call exits 0 first, so it neither logs nor runs `body`.
fn logging_tmux(body: &str) -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let log = dir.path().join("argv.log");
    let bin = dir.path().join("fake-tmux");
    let script = format!(
        "#!/bin/sh\n[ \"$1\" = '{READY_ARG}' ] && exit 0\n\
         printf '%s\\n' \"$*\" >> '{}'\n{body}\n",
        log.display()
    );
    trusty_common::exec_stub::write_executable(&bin, script).expect("fake tmux");
    (dir, bin, log)
}

/// Error arm (Fail-Open Check, #11175): a socket outside the socket directory
/// names no reachable server, so the gate defers and runs no tmux at all —
/// never the default server in its place.
/// Test: itself.
#[serial_test::serial]
#[tokio::test]
async fn an_unroutable_socket_defers_without_running_tmux_11175() {
    let (dir, bin, log) = logging_tmux("");
    let socket = std::path::Path::new("/elsewhere/tm-ws-x");
    let pane = crate::core::tmux::with_tmux_binary(bin, async {
        super::session_end_pane_in(
            "tm-proj",
            Some(socket),
            dir.path(),
            &AlwaysIdleProbe,
            // #12427: the production budget; no tmux runs on this path.
            PROBE_BUDGET,
        )
    })
    .await;
    assert_eq!(pane, SessionEndPane::Unreachable);
    assert!(pane.defers(), "an unroutable socket must defer the stop");
    assert!(
        !log.exists(),
        "no tmux call may run for an unroutable socket"
    );
}

/// Timeout arm (#11175): a workspace server that never answers is listed
/// within the probe budget, and the stop proceeds as for a failed listing.
/// Test: itself.
#[serial_test::serial]
#[tokio::test]
async fn a_hung_workspace_server_lets_the_stop_proceed_in_time_11175() {
    // `sleep 8` outlives the bound asserted below, so the fake reads as hung.
    let (dir, bin, log) = logging_tmux("sleep 8");
    let socket = dir.path().join("tm-ws-hung-11175");
    // #12427: start the timed call with an exec-ready fake, so the budget
    // expires on the fake's `sleep`, not on its first exec.
    wait_until_exec_ready(&bin);
    let started = std::time::Instant::now();
    let pane = crate::core::tmux::with_tmux_binary(bin, async {
        super::session_end_pane_in(
            "tm-proj",
            Some(&socket),
            dir.path(),
            &AlwaysIdleProbe,
            // #12427: the production budget, so this proves the real bound.
            PROBE_BUDGET,
        )
    })
    .await;
    let took = started.elapsed();
    assert_eq!(pane, SessionEndPane::NotSeen);
    assert!(
        !pane.defers(),
        "a listing that outlives the budget proceeds"
    );
    // #12427: the bound is the production budget plus 3 s for the probe
    // thread's spawn and the channel hand-off under load; it stays below the
    // fake's 8 s `sleep`, so a gate that waited on the fake fails it.
    let bound = PROBE_BUDGET + std::time::Duration::from_secs(3);
    assert!(
        took < bound,
        "the gate must return within the probe budget, took {took:?}"
    );
    // #12427: the abandoned listing writes its argv on its own thread, which
    // can lag the gate's return. Wait for the fake's own complete log line;
    // the 10 s ceiling only turns a fake that never ran into a failure.
    let argv = wait_for_logged_line(&log);
    assert!(argv.starts_with("-L tm-ws-hung-11175 "), "{argv}");
}

/// The first complete line the logging fake wrote to `log`.
fn wait_for_logged_line(log: &std::path::Path) -> String {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        if let Ok(argv) = std::fs::read_to_string(log)
            && argv.contains('\n')
        {
            return argv;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the fake tmux never logged its argv to {}",
            log.display()
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}
