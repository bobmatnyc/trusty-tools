//! Stalled-endpoint harness for the Bedrock attempt-timeout tests (#12677).
//!
//! Why: both Bedrock clients prove the same policy against the same local
//! endpoint, so the harness lives once, beside the policy.
//! What: a local HTTP listener that records each request head and hands the
//! socket to a caller-supplied handler, plus the constants and the header
//! reader the tests share. No AWS call is made; credentials are fake.
//! Test: used by `crate::inference::bedrock::attempt_timeout_tests` and
//! `crate::chat::bedrock_impl::attempt_timeout_tests`.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::net::{TcpListener, TcpStream};

/// SigV4's validity window: Bedrock refuses a request signed longer ago.
pub(crate) const SIGV4_WINDOW: Duration = Duration::from_secs(300);
/// Over one second, SigV4's date resolution, so each re-signed attempt
/// carries a new date and therefore a new signature.
pub(crate) const SIGNING_ATTEMPT: Duration = Duration::from_millis(1100);
/// Outer guard: a call the attempt bound fails to end fails the test here.
pub(crate) const GUARD: Duration = Duration::from_secs(20);
/// The SDK's default attempt count, which #12677 leaves unchanged.
pub(crate) const SDK_DEFAULT_ATTEMPTS: usize = 3;

/// Request heads the local endpoint received, one per attempt.
pub(crate) type Heads = Arc<Mutex<Vec<String>>>;

/// Read one HTTP request head (through the blank line) from `sock`.
async fn read_head(sock: &mut TcpStream) -> String {
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    while !buf.ends_with(b"\r\n\r\n") {
        match sock.read(&mut byte).await {
            Ok(1) => buf.push(byte[0]),
            _ => break,
        }
    }
    String::from_utf8_lossy(&buf).to_lowercase()
}

/// Bind a local endpoint whose connections `serve` handles, recording heads.
pub(crate) async fn endpoint<F, Fut>(serve: F) -> (String, Heads)
where
    F: Fn(TcpStream) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    let heads: Heads = Arc::default();
    let seen = Arc::clone(&heads);
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let head = read_head(&mut sock).await;
            seen.lock().expect("heads lock").push(head);
            tokio::spawn(serve(sock));
        }
    });
    (url, heads)
}

/// A local endpoint that accepts and never answers.
pub(crate) async fn stalled_endpoint() -> (String, Heads) {
    endpoint(|sock| async move {
        tokio::time::sleep(GUARD).await;
        drop(sock);
    })
    .await
}

/// Take the crate-wide env lock for a test's whole network section.
///
/// The SDK's default client reads the proxy variables at every dial, and
/// `http_client`'s tests export `HTTP_PROXY` while holding this lock.
pub(crate) fn proxy_env_guard() -> MutexGuard<'static, ()> {
    // #12965: excludes the in-process HTTP_PROXY setter for every dial, retries included.
    crate::data_dir::ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// The value of header `name` in a lowercased request head.
pub(crate) fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines()
        .find_map(|l| l.strip_prefix(name)?.strip_prefix(':').map(str::trim))
}

/// Assert `heads` holds the SDK's default attempts, each signed anew.
///
/// Attempts are more than a second apart, so a reused signature would show
/// as a repeated `Authorization` header.
pub(crate) fn assert_resigned_default_attempts(heads: &Heads) {
    let heads = heads.lock().expect("heads lock").clone();
    assert_eq!(
        heads.len(),
        SDK_DEFAULT_ATTEMPTS,
        "the SDK's default attempts: {heads:?}"
    );
    let mut auths = Vec::new();
    for (i, head) in heads.iter().enumerate() {
        let attempt = header(head, "amz-sdk-request").unwrap_or_default();
        assert!(attempt.contains(&format!("attempt={}", i + 1)), "{head}");
        let auth = header(head, "authorization");
        assert!(auth.is_some(), "attempt {} unsigned", i + 1);
        assert!(
            !auths.contains(&auth),
            "attempt {} reused a signature",
            i + 1
        );
        auths.push(auth);
    }
}
