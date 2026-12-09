//! Stalled-endpoint harness for the Bedrock attempt-timeout tests (#12677).
//!
//! Why: both Bedrock clients prove the same policy against the same local
//! endpoint, so the harness lives once, beside the policy.
//! What: a local HTTP listener that records each request head and hands the
//! socket to a caller-supplied handler, plus the constants and the header
//! reader the tests share. No AWS call is made; credentials are fake.
//! Test: used by `crate::inference::bedrock::attempt_timeout_tests` and
//! `crate::chat::bedrock_impl::attempt_timeout_tests`;
//! `dialling_tests_reach_loopback_with_a_dead_proxy_exported` below.

use std::ffi::OsString;
use std::process::Command;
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
/// The proxy variables the SDK's default client reads at every dial.
const PROXY_VARS: [&str; 6] = [
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
];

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

/// A test's network section: `ENV_LOCK` held and no proxy variable set.
///
/// Why (#12965): the SDK's default client reads the proxy variables at every
/// dial and has no loopback bypass, so a proxy exported before the test
/// binary started diverted the loopback dial; the lock alone excludes only
/// in-process setters such as `http_client`'s tests.
/// What: [`proxy_env_guard`] removes each set variable in [`PROXY_VARS`]
/// under the lock; drop restores them, then releases the lock, on unwind
/// too. Production clients still read the environment.
/// Test: `dialling_tests_reach_loopback_with_a_dead_proxy_exported`.
pub(crate) struct ProxyFreeEnv {
    removed: Vec<(&'static str, OsString)>,
    _lock: MutexGuard<'static, ()>,
}

impl Drop for ProxyFreeEnv {
    fn drop(&mut self) {
        for (key, value) in self.removed.drain(..) {
            // SAFETY: `_lock` (`ENV_LOCK`) is still held; it drops after this body.
            unsafe { std::env::set_var(key, value) };
        }
    }
}

/// Take the crate-wide env lock and clear the proxy variables for a test's
/// whole network section, retries included; see [`ProxyFreeEnv`].
pub(crate) fn proxy_env_guard() -> ProxyFreeEnv {
    let lock = crate::data_dir::ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut removed = Vec::new();
    for key in PROXY_VARS {
        if let Some(value) = std::env::var_os(key) {
            // #12965: an ambient proxy would receive the loopback dial.
            // SAFETY: `ENV_LOCK` is held, the crate's env-mutation lock (#6575).
            unsafe { std::env::remove_var(key) };
            removed.push((key, value));
        }
    }
    ProxyFreeEnv {
        removed,
        _lock: lock,
    }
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

/// Full paths of the attempt-timeout tests that dial their loopback endpoint,
/// each paired with whether this build compiles it.
const DIALLING_TESTS: [(bool, &str); 5] = [
    (
        cfg!(feature = "bedrock"),
        "chat::bedrock_impl::attempt_timeout_tests::stalled_provider_stream_is_retried_with_fresh_signatures_then_times_out",
    ),
    (
        cfg!(feature = "bedrock-client"),
        "inference::bedrock::attempt_timeout_tests::stalled_stream_is_retried_with_fresh_signatures_then_times_out",
    ),
    (
        cfg!(feature = "bedrock-client"),
        "inference::bedrock::attempt_timeout_tests::stalled_stream_attempt_is_retried_and_second_attempt_streams",
    ),
    (
        cfg!(feature = "bedrock-client"),
        "inference::bedrock::attempt_timeout_tests::stalled_unary_call_has_no_attempt_bound",
    ),
    (
        cfg!(feature = "bedrock-client"),
        "inference::bedrock::attempt_timeout_tests::open_stream_outlives_the_attempt_bound",
    ),
];

/// The dialling tests pass with a dead proxy exported before they start.
///
/// Why (#12965): the SDK's default client reads the proxy variables at every
/// dial, so an ambient dead proxy turned each loopback dial into "connection
/// refused"; `ENV_LOCK` alone excludes only in-process setters.
/// What: re-runs this test binary on exactly [`DIALLING_TESTS`], with every
/// variable in [`PROXY_VARS`] pointing at a released loopback port and no
/// `NO_PROXY` bypass, and asserts each one passed. Each of them asserts how
/// many request heads its own endpoint received, so a pass proves the dial
/// reached the endpoint. The child carries the proxy from its start, as an
/// export does; this process's environment is never written.
/// Test: this is the test.
#[test]
fn dialling_tests_reach_loopback_with_a_dead_proxy_exported() {
    let names: Vec<&str> = DIALLING_TESTS
        .iter()
        .filter_map(|&(built, name)| built.then_some(name))
        .collect();
    assert!(
        !names.is_empty(),
        "no dialling test is compiled in this build"
    );
    let dead = std::net::TcpListener::bind("127.0.0.1:0").expect("bind to free a port");
    let proxy = format!("http://{}", dead.local_addr().expect("dead addr"));
    drop(dead);

    let exe = std::env::current_exe().expect("the test binary's own path");
    let mut child = Command::new(exe);
    child.arg("--exact").args(&names);
    for var in PROXY_VARS {
        child.env(var, &proxy);
    }
    for var in [
        "NO_PROXY",
        "no_proxy",
        "REQUEST_METHOD",
        "RUST_TEST_NOCAPTURE",
    ] {
        child.env_remove(var);
    }
    let out = child.output().expect("run the dialling tests in a child");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);

    let failed: Vec<&str> = names
        .iter()
        .copied()
        .filter(|name| !stdout.contains(&format!("{name} ... ok")))
        .collect();
    assert!(
        failed.is_empty(),
        "with {proxy} exported, these never reached their loopback endpoint: {failed:?}\n\
         {stdout}\n{stderr}"
    );
    assert!(
        out.status.success(),
        "child exit {:?}\n{stdout}\n{stderr}",
        out.status
    );
}
