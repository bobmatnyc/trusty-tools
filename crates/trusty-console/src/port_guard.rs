//! Bind-address preflight for `serve` (#12849).
//!
//! Why: a held port made `serve` fail its bind and exit 1, and launchd
//! relaunched it every 10 s (`ThrottleInterval`) for as long as the holder
//! lived. A hand-started console holding 7788 kept the LaunchAgent in that
//! loop until the job was disabled, and nothing re-enabled it (#12849).
//! What: [`await_free_port`] runs before `serve` builds anything. A free
//! address proceeds. An address held by a live trusty-console ends `serve`
//! successfully after one INFO line, so launchd (`SuccessfulExit=false`) does
//! not relaunch it. An address held by anything else is reported once at WARN;
//! the console then re-checks in-process on [`RETRY_BASE`] doubling to
//! [`RETRY_CAP`], logging each re-check at DEBUG, and proceeds once the address
//! frees. No new process starts while it waits.
//! Test: `holder_of_classifies_a_real_bound_socket_12849`;
//! `serve_exits_ok_when_a_live_console_holds_the_port_12849` and
//! `serve_reports_a_foreign_holder_once_and_waits_12849` in
//! `serve_lifecycle_tests.rs`.

use std::net::SocketAddr;
use std::time::Duration;

use tracing::info;

use crate::retry::{exponential_delay, warn_or_debug};

/// First re-check delay while a foreign process holds the port.
pub const RETRY_BASE: Duration = Duration::from_secs(1);

/// Longest delay between re-checks while a foreign process holds the port.
pub const RETRY_CAP: Duration = Duration::from_secs(60);

/// Budget for the `GET /health` that identifies a console holder.
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// Who holds a bind address the console wants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortHolder {
    /// Not held: the address binds, or fails for a reason other than
    /// `EADDRINUSE`, which the real bind then reports unchanged.
    Free,
    /// A live trusty-console: the console discovery file names this address
    /// and the address answers `GET /health` with 200 and a console body
    /// (numeric `uptime_secs`), or 401 when the console's token gate is on.
    /// `version` comes from a 200 body.
    Console {
        /// The holder's `/health` version, when it answered 200.
        version: Option<String>,
    },
    /// Any other process.
    Foreign,
}

/// What `serve` does after the preflight.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Preflight {
    /// Every address is free; build the console and bind.
    Proceed,
    /// A live console already serves `addr`; `serve` returns `Ok`.
    AlreadyServed {
        /// The address the live console holds.
        addr: SocketAddr,
    },
}

/// Classify the holder of `addr`.
///
/// Why: "exit 0" is right only when the holder is another console; for any
/// other holder the console must keep trying (#12849).
/// What: tries a real bind. `EADDRINUSE` with `recorded == Some(addr)` (the
/// console discovery file) and, within [`PROBE_TIMEOUT`], a `/health` answer
/// of 200 with a numeric `uptime_secs` (the console's `health_handler` body)
/// or 401 is [`PortHolder::Console`]; any other `EADDRINUSE` is
/// [`PortHolder::Foreign`]. The discovery file outlives a stopped console, so
/// the address match alone does not prove the holder is a console.
/// Test: `holder_of_classifies_a_real_bound_socket_12849`,
/// `holder_of_takes_a_200_without_uptime_for_foreign_12849`.
pub async fn holder_of(addr: SocketAddr, recorded: Option<SocketAddr>) -> PortHolder {
    match tokio::net::TcpListener::bind(addr).await {
        Ok(_) => return PortHolder::Free,
        Err(e) if e.kind() != std::io::ErrorKind::AddrInUse => return PortHolder::Free,
        Err(_) => {}
    }
    if recorded != Some(addr) {
        return PortHolder::Foreign;
    }
    match probe_health(addr).await {
        Some(version) => PortHolder::Console { version },
        None => PortHolder::Foreign,
    }
}

/// `GET /health` on `addr`: `Some(version)` for 200 with a numeric
/// `uptime_secs`, `Some(None)` for 401, `None` for anything else or no answer.
// #12849: gap: a 401 has no body to check, so any token-gated holder counts as a console.
async fn probe_health(addr: SocketAddr) -> Option<Option<String>> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(PROBE_TIMEOUT)
        .build()
        .ok()?;
    let resp = client
        .get(format!("http://{addr}/health"))
        .send()
        .await
        .ok()?;
    match resp.status() {
        reqwest::StatusCode::OK => {
            let body: serde_json::Value = resp.json().await.ok()?;
            // #12849: only the console's own health body carries `uptime_secs`.
            body.get("uptime_secs")?.as_u64()?;
            Some(body["version"].as_str().map(str::to_owned))
        }
        reqwest::StatusCode::UNAUTHORIZED => Some(None),
        _ => None,
    }
}

/// Wait until every address in `addrs` is free, or a live console holds one.
///
/// Why: replaces an exit-1 crash loop with one report and an in-process
/// backoff (#12849).
/// What: checks `addrs` in order with [`holder_of`], reading `recorded()`
/// fresh for each check. A console holder returns
/// [`Preflight::AlreadyServed`] after one INFO line naming the address and
/// holder. A foreign holder logs WARN on the first check and DEBUG after,
/// then sleeps `base` doubling to `cap`. When all addresses are free it
/// returns [`Preflight::Proceed`], with an INFO line if it had waited.
/// Test: `serve_exits_ok_when_a_live_console_holds_the_port_12849`,
/// `serve_reports_a_foreign_holder_once_and_waits_12849`.
pub async fn await_free_port<F>(
    addrs: &[SocketAddr],
    recorded: F,
    base: Duration,
    cap: Duration,
) -> Preflight
where
    F: Fn() -> Option<SocketAddr>,
{
    let mut failures: u32 = 0;
    loop {
        let mut foreign = None;
        for &addr in addrs {
            match holder_of(addr, recorded()).await {
                PortHolder::Free => {}
                PortHolder::Console { version } => {
                    info!(
                        %addr,
                        holder = "trusty-console",
                        holder_version = version.as_deref().unwrap_or("unknown"),
                        "trusty-console: {addr} is already served by a live trusty-console; \
                         this instance exits"
                    );
                    return Preflight::AlreadyServed { addr };
                }
                PortHolder::Foreign => {
                    foreign = Some(addr);
                    break;
                }
            }
        }
        let Some(addr) = foreign else {
            if failures > 0 {
                info!(
                    attempts = failures,
                    "trusty-console: bind address is free; starting"
                );
            }
            return Preflight::Proceed;
        };
        failures = failures.saturating_add(1);
        let delay = exponential_delay(failures, base, cap);
        warn_or_debug!(
            failures == 1,
            %addr,
            holder = "another process (not trusty-console)",
            retry_in_secs = delay.as_secs_f32(),
            "trusty-console: {addr} is held by another process; waiting for it to free"
        );
        tokio::time::sleep(delay).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Serve `/health` on a real 127.0.0.1:0 socket with `status` and the
    /// console's own body shape.
    async fn health_server(status: axum::http::StatusCode) -> SocketAddr {
        let body = serde_json::json!({"status": "ok", "version": "9.9.9", "uptime_secs": 42});
        health_server_with(status, body).await
    }

    /// Serve `/health` on a real 127.0.0.1:0 socket with `status` and `body`.
    async fn health_server_with(
        status: axum::http::StatusCode,
        body: serde_json::Value,
    ) -> SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        let app = axum::Router::new().route(
            "/health",
            axum::routing::get(move || {
                let body = body.clone();
                async move { (status, axum::Json(body)) }
            }),
        );
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        addr
    }

    /// Why: #12849 — only a holder that is provably a console may make
    /// `serve` exit 0; everything else must be waited out.
    /// What: real sockets on 127.0.0.1:0 — a released port is `Free`; a
    /// `/health` server named by the discovery address is `Console` (200
    /// with the console body and its version, 401 without); the same server
    /// not named is `Foreign`; a socket that answers no HTTP is `Foreign`.
    /// Test: this test.
    #[tokio::test]
    async fn holder_of_classifies_a_real_bound_socket_12849() {
        let released = std::net::TcpListener::bind("127.0.0.1:0")
            .expect("bind")
            .local_addr()
            .expect("addr");
        assert_eq!(holder_of(released, Some(released)).await, PortHolder::Free);

        let ok = health_server(axum::http::StatusCode::OK).await;
        let want = PortHolder::Console {
            version: Some("9.9.9".to_owned()),
        };
        assert_eq!(holder_of(ok, Some(ok)).await, want);
        assert_eq!(holder_of(ok, None).await, PortHolder::Foreign);

        let gated = health_server(axum::http::StatusCode::UNAUTHORIZED).await;
        let want = PortHolder::Console { version: None };
        assert_eq!(holder_of(gated, Some(gated)).await, want);

        let mute = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let mute_addr = mute.local_addr().expect("addr");
        drop(std::thread::spawn(move || {
            for conn in mute.incoming() {
                drop(conn);
            }
        }));
        assert_eq!(
            holder_of(mute_addr, Some(mute_addr)).await,
            PortHolder::Foreign
        );
    }

    /// Why: #12849 — the discovery file outlives a stopped console, so a
    /// foreign server on the same port that answers `/health` 200 with JSON
    /// was taken for a console and `serve` exited 0, leaving no console.
    /// What: a real `/health` server on 127.0.0.1:0, named by the discovery
    /// address, answering 200 with JSON that lacks `uptime_secs` (absent, then
    /// non-numeric) is `Foreign`.
    /// Test: this test.
    #[tokio::test]
    async fn holder_of_takes_a_200_without_uptime_for_foreign_12849() {
        let bodies = [
            serde_json::json!({"status": "ok", "version": "1.2.3"}),
            serde_json::json!({"status": "ok", "version": "1.2.3", "uptime_secs": "42"}),
        ];
        for body in bodies {
            let addr = health_server_with(axum::http::StatusCode::OK, body.clone()).await;
            assert_eq!(
                holder_of(addr, Some(addr)).await,
                PortHolder::Foreign,
                "a 200 /health body without a numeric uptime_secs is not a console: {body}"
            );
        }
    }
}
