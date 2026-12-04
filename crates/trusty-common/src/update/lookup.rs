//! Fallible crates.io version lookup (#12480).
//!
//! Why: `check_crates_io` returns `None` both when the lookup fails and when
//! no newer version exists, so an interactive caller (`upgrade`, `tm
//! reinstall`) reported "up to date" after a network failure. A caller that
//! must tell the two apart needs a `Result`.
//! What: [`lookup_crates_io`] answers `Ok(Some)` for a newer release,
//! `Ok(None)` when the running version is current, and `Err(LookupError)`
//! when crates.io could not be asked or its answer could not be read.
//! Test: `lookup_failures_are_errors`, `lookup_distinguishes_newer_from_current`.

use std::time::Duration;

use super::{CratesIoResponse, NETWORK_TIMEOUT_SECS, UpdateInfo, is_newer};

/// Base URL of the crates.io crate-metadata API.
const CRATES_IO_API: &str = "https://crates.io/api/v1/crates";

/// Why the crates.io lookup produced no answer.
#[derive(Debug, thiserror::Error)]
#[error("could not check crates.io for {crate_name}: {reason}")]
pub struct LookupError {
    /// The crate whose latest version was asked for.
    pub crate_name: String,
    /// The transport, status or parse failure, in one line.
    pub reason: String,
}

/// Query crates.io for a release of `crate_name` newer than `current_version`.
///
/// Why (#12480): an interactive update check must not report "up to date"
/// when crates.io was never reached.
/// What: GETs `https://crates.io/api/v1/crates/{crate_name}` with the
/// descriptive User-Agent crates.io requires and a short timeout. Reads
/// `max_stable_version`, then `newest_version`, then `max_version`. Returns
/// `Ok(Some)` only when that version is strictly newer, `Ok(None)` when it is
/// not, and `Err` on a client-build, transport, non-2xx, parse or
/// missing-version failure.
/// Test: `lookup_failures_are_errors`, `lookup_distinguishes_newer_from_current`.
pub async fn lookup_crates_io(
    crate_name: &str,
    current_version: &str,
) -> Result<Option<UpdateInfo>, LookupError> {
    let user_agent =
        format!("{crate_name}/{current_version} (https://github.com/bobmatnyc/trusty-tools)");
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(NETWORK_TIMEOUT_SECS))
        .user_agent(&user_agent)
        .build()
        .map_err(|e| fail(crate_name, format!("building the HTTP client: {e}")))?;
    lookup_at(&client, CRATES_IO_API, crate_name, current_version).await
}

/// [`lookup_crates_io`] against an explicit client and API base.
///
/// Why: lets the tests point the lookup at a local responder.
/// What: the whole lookup after the client is built.
/// Test: as [`lookup_crates_io`].
async fn lookup_at(
    client: &reqwest::Client,
    api_base: &str,
    crate_name: &str,
    current_version: &str,
) -> Result<Option<UpdateInfo>, LookupError> {
    let url = format!("{api_base}/{crate_name}");
    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| fail(crate_name, format!("request failed: {e}")))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(fail(crate_name, format!("crates.io answered {status}")));
    }
    let payload: CratesIoResponse = resp
        .json()
        .await
        .map_err(|e| fail(crate_name, format!("unreadable response: {e}")))?;
    let latest = payload
        .krate
        .max_stable_version
        .or(payload.krate.newest_version)
        .or(payload.krate.max_version)
        .ok_or_else(|| fail(crate_name, "response names no version".to_owned()))?;
    if !is_newer(&latest, current_version) {
        return Ok(None);
    }
    Ok(Some(UpdateInfo {
        crate_name: crate_name.to_owned(),
        current: current_version.to_owned(),
        latest,
    }))
}

fn fail(crate_name: &str, reason: String) -> LookupError {
    LookupError {
        crate_name: crate_name.to_owned(),
        reason,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Serve one canned HTTP response on a loopback port; return the API base.
    async fn serve_once(status: &'static str, body: &'static str) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        tokio::spawn(async move {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let mut buf = vec![0u8; 4096];
            let mut seen = Vec::new();
            while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
                match sock.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => seen.extend_from_slice(&buf[..n]),
                }
            }
            let reply = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(reply.as_bytes()).await;
        });
        format!("http://{addr}/api/v1/crates")
    }

    fn client() -> reqwest::Client {
        reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .expect("test client")
    }

    /// A port with nothing listening on it.
    async fn dead_base() -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        drop(listener);
        format!("http://{addr}/api/v1/crates")
    }

    /// Why (#12480): every failure used to read as "no newer version".
    /// What: a refused connection, a 503, an unreadable body and a body with
    /// no version each return `Err`, never `Ok(None)`.
    /// Test: This is the test.
    #[tokio::test]
    async fn lookup_failures_are_errors() {
        let cases = [
            ("refused", dead_base().await),
            ("503", serve_once("503 Service Unavailable", "{}").await),
            ("bad json", serve_once("200 OK", "not json").await),
            ("no version", serve_once("200 OK", r#"{"crate":{}}"#).await),
        ];
        for (label, base) in cases {
            let got = lookup_at(&client(), &base, "trusty-x", "1.0.0").await;
            let err = got.expect_err(label);
            assert!(
                err.to_string().contains("could not check"),
                "{label}: {err}"
            );
        }
    }

    /// Why (#12480): a successful lookup must still separate "newer" from
    /// "current" once failures are split off.
    /// What: crates.io at 1.2.0 answers `Some` for 1.1.0 and `None` for 1.2.0.
    /// Test: This is the test.
    #[tokio::test]
    async fn lookup_distinguishes_newer_from_current() {
        let body = r#"{"crate":{"max_stable_version":"1.2.0"}}"#;
        let base = serve_once("200 OK", body).await;
        let newer = lookup_at(&client(), &base, "trusty-x", "1.1.0").await;
        assert_eq!(
            newer.expect("lookup ok").map(|u| u.latest),
            Some("1.2.0".to_owned())
        );
        let base = serve_once("200 OK", body).await;
        let current = lookup_at(&client(), &base, "trusty-x", "1.2.0").await;
        assert!(current.expect("lookup ok").is_none());
    }
}
