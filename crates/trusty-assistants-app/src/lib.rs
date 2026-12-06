//! Trusty Assistants desktop window (Tauri 2).
//!
//! Why: the owner wants Trusty Assistants in a desktop window (#12453). The UI
//! already exists: the Python chat server on 127.0.0.1:47617, run by the
//! `com.bobmatnyc.ta-chat` LaunchAgent. This crate only frames it, so a server
//! change ships by restarting that job, never by rebuilding the app.
//! What: opens one window on the bundled waiting page (`static/index.html`),
//! probes the server's port on a background thread every [`RETRY_INTERVAL`],
//! and navigates the window to [`SERVER_URL`] once a TCP connect succeeds. No
//! IPC command, no frontend build, no configuration.
//! Test: `wait_until_reachable_returns_once_the_port_opens` and the other unit
//! tests below; the window itself by launching the bundle
//! (`docs/reference/ta-app.md`).

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream};
use std::thread;
use std::time::Duration;

use tauri::Manager;

/// The chat server the window shows.
pub const SERVER_URL: &str = "http://127.0.0.1:47617";

/// The socket address behind [`SERVER_URL`]; the probe connects here.
pub const SERVER_ADDR: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 47617));

/// Upper bound on one probe's TCP connect.
pub const PROBE_TIMEOUT: Duration = Duration::from_millis(500);

/// Pause between failed probes. `static/index.html` states this value.
pub const RETRY_INTERVAL: Duration = Duration::from_secs(2);

/// Label of the one window `tauri.conf.json` declares.
const MAIN_WINDOW: &str = "main";

/// Returns whether a TCP connect to `addr` succeeds within `timeout`.
pub fn server_reachable(addr: SocketAddr, timeout: Duration) -> bool {
    TcpStream::connect_timeout(&addr, timeout).is_ok()
}

/// Why: the window must not navigate to a server that is down — WebKit would
/// show its own error page and never retry.
/// What: probes `addr` until a connect succeeds, sleeping `interval` after each
/// failure; returns the number of failed probes. Blocks forever while the port
/// stays closed, so callers run it off the main thread.
/// Test: `wait_until_reachable_returns_once_the_port_opens`,
/// `wait_until_reachable_returns_zero_when_the_port_is_open`.
pub fn wait_until_reachable(addr: SocketAddr, timeout: Duration, interval: Duration) -> u32 {
    wait_until_reachable_at(|| addr, timeout, interval)
}

/// [`wait_until_reachable`] with the probed address read from `target` before
/// each probe. #12453: lets a test open a fresh ephemeral port mid-wait instead
/// of rebinding a probed one (`scripts/check_no_tcp_listeners.sh`).
/// Test: `wait_until_reachable_returns_once_the_port_opens`.
fn wait_until_reachable_at(
    mut target: impl FnMut() -> SocketAddr,
    timeout: Duration,
    interval: Duration,
) -> u32 {
    let mut failed: u32 = 0;
    while !server_reachable(target(), timeout) {
        failed = failed.saturating_add(1);
        thread::sleep(interval);
    }
    failed
}

/// Why: entry point for the `trusty-assistants-app` binary.
/// What: builds the Tauri app; its setup hook starts the probe thread, which
/// navigates the main window to [`SERVER_URL`] when the server answers. Errors
/// from window lookup, URL parsing or thread spawn abort the launch; a failed
/// navigation is logged to stderr (the LaunchAgent's log file).
/// Test: launching the bundle; the probe logic by the unit tests below.
pub fn run() -> tauri::Result<()> {
    tauri::Builder::default()
        .setup(|app| {
            let window = app
                .get_webview_window(MAIN_WINDOW)
                .ok_or("tauri.conf.json declares no window labelled \"main\"")?;
            let url: tauri::Url = SERVER_URL.parse()?;
            thread::Builder::new()
                .name("ta-app-server-probe".into())
                .spawn(move || {
                    if !server_reachable(SERVER_ADDR, PROBE_TIMEOUT) {
                        eprintln!(
                            "trusty-assistants-app: {SERVER_URL} is not reachable; retrying every {}s",
                            RETRY_INTERVAL.as_secs()
                        );
                    }
                    wait_until_reachable(SERVER_ADDR, PROBE_TIMEOUT, RETRY_INTERVAL);
                    if let Err(err) = window.navigate(url) {
                        eprintln!("trusty-assistants-app: could not open {SERVER_URL}: {err}");
                    }
                })?;
            Ok(())
        })
        .run(tauri::generate_context!())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::time::Instant;

    const FAST: Duration = Duration::from_millis(200);

    /// A loopback address with nothing listening on it.
    fn closed_addr() -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind an ephemeral port");
        listener.local_addr().expect("listener has an address")
    }

    #[test]
    fn server_url_and_server_addr_name_the_same_endpoint() {
        let url: tauri::Url = SERVER_URL.parse().expect("SERVER_URL parses");
        assert_eq!(url.scheme(), "http");
        assert_eq!(url.host_str(), Some("127.0.0.1"));
        assert_eq!(url.port(), Some(SERVER_ADDR.port()));
        assert_eq!(SERVER_ADDR.ip().to_string(), "127.0.0.1");
    }

    #[test]
    fn server_reachable_is_false_for_a_closed_port() {
        assert!(!server_reachable(closed_addr(), FAST));
    }

    #[test]
    fn wait_until_reachable_returns_zero_when_the_port_is_open() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind an ephemeral port");
        let addr = listener.local_addr().expect("listener has an address");
        assert_eq!(wait_until_reachable(addr, FAST, FAST), 0);
    }

    #[test]
    fn wait_until_reachable_returns_once_the_port_opens() {
        let closed = closed_addr();
        let (opened_tx, opened_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let opener = thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            // A fresh ephemeral port: a test may not rebind a probed one.
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind an ephemeral port");
            let addr = listener.local_addr().expect("listener has an address");
            opened_tx.send(addr).expect("publish the opened port");
            // Hold the port open until the test has probed it.
            let _ = done_rx.recv_timeout(Duration::from_secs(5));
            drop(listener);
        });
        let mut target = closed;
        let started = Instant::now();
        let failed = wait_until_reachable_at(
            || {
                if let Ok(opened) = opened_rx.try_recv() {
                    target = opened;
                }
                target
            },
            FAST,
            Duration::from_millis(50),
        );
        assert!(
            failed >= 1,
            "no port was open at first, got {failed} failures"
        );
        // Returned because the port opened, not after a fixed number of tries.
        assert_ne!(target, closed, "returned before the port opened");
        assert!(
            server_reachable(target, FAST),
            "the opened port is reachable"
        );
        assert!(started.elapsed() < Duration::from_secs(2));
        done_tx.send(()).expect("release the opener");
        opener.join().expect("opener thread");
    }
}
