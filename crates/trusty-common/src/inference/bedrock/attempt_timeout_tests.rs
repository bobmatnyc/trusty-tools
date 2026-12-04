//! Per-attempt timeout and re-signed retries for `ConverseStream` (#12677).
//!
//! Why: an unbounded attempt let a signed `ConverseStream` request reach
//! Bedrock after its SigV4 signature expired.
//! What: asserts the bound sits on the stream operation only, drives a
//! stalled local endpoint through re-signed retries to a typed timeout, shows
//! a stalled unary call is not bounded, and proves an open stream outlives
//! the bound.
//! Test: the tests below.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use aws_sdk_bedrockruntime::Client as BedrockRuntimeClient;
use aws_sdk_bedrockruntime::config::Credentials;
use futures_util::StreamExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::{ATTEMPT_TIMEOUT, BedrockAdapter, stream_attempt_override};
use crate::inference::error::{BedrockError, InferenceError};
use crate::inference::streaming::{ChatStream, ChatStreamEvent};
use crate::inference::types::{ChatMessage, ChatRequest};

/// SigV4's validity window: Bedrock refuses a request signed longer ago.
const SIGV4_WINDOW: Duration = Duration::from_secs(300);
/// A short attempt bound so the network tests run in seconds.
const TEST_ATTEMPT: Duration = Duration::from_millis(500);
/// Over one second, SigV4's date resolution, so each re-signed attempt
/// carries a new date and therefore a new signature.
const SIGNING_ATTEMPT: Duration = Duration::from_millis(1100);
/// Outer guard: a call the attempt bound fails to end fails the test here.
const GUARD: Duration = Duration::from_secs(20);
/// The SDK's default attempt count, which #12677 leaves unchanged.
const SDK_DEFAULT_ATTEMPTS: usize = 3;

/// Request heads the local endpoint received, one per attempt.
type Heads = Arc<Mutex<Vec<String>>>;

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
async fn endpoint<F, Fut>(serve: F) -> (String, Heads)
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
async fn stalled_endpoint() -> (String, Heads) {
    endpoint(|sock| async move {
        tokio::time::sleep(GUARD).await;
        drop(sock);
    })
    .await
}

/// An adapter for `url` with fake credentials and a short stream bound.
async fn adapter_for(url: &str, bound: Duration) -> BedrockAdapter {
    let config = aws_config::defaults(aws_config::BehaviorVersion::latest())
        .region(aws_types::region::Region::new("us-east-1"))
        .credentials_provider(Credentials::new("AKIDTEST", "secret", None, None, "test"))
        .endpoint_url(url)
        .load()
        .await;
    let mut adapter = BedrockAdapter::with_client("us-east-1", BedrockRuntimeClient::new(&config));
    adapter.stream_attempt_timeout = bound;
    adapter
}

/// A minimal request.
fn request() -> ChatRequest {
    ChatRequest::new(
        "bedrock/us.anthropic.claude-sonnet-4-6",
        vec![ChatMessage::user("hi")],
    )
}

/// The value of header `name` in a lowercased request head.
fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines()
        .find_map(|l| l.strip_prefix(name)?.strip_prefix(':').map(str::trim))
}

/// The attempt bound is on the stream operation, not on the client.
///
/// Why (#12677): `ConverseStream` attempts had no timeout, while unary
/// `Converse` must stay unbounded for long generations.
/// What: the production client carries no attempt timeout; the stream
/// override carries [`ATTEMPT_TIMEOUT`], under the SigV4 window, and keeps
/// the client's connect timeout.
/// Test: this test.
#[tokio::test]
async fn only_the_stream_operation_carries_the_attempt_bound() {
    let adapter = BedrockAdapter::new(Some("us-east-1"));
    let client = adapter.client().await.expect("client builds");
    let base = client.config().timeout_config();
    let client_attempt = base.and_then(|t| t.operation_attempt_timeout());
    assert_eq!(client_attempt, None, "unary Converse must stay unbounded");

    let stream = stream_attempt_override(base, adapter.stream_attempt_timeout).build();
    let timeouts = stream.timeout_config().expect("override sets timeouts");
    let attempt = timeouts.operation_attempt_timeout();
    assert!(
        matches!(attempt, Some(d) if d < SIGV4_WINDOW),
        "stream attempt timeout must be set below {SIGV4_WINDOW:?}, got {attempt:?}"
    );
    assert_eq!(attempt, Some(ATTEMPT_TIMEOUT));
    assert_eq!(
        timeouts.connect_timeout(),
        base.and_then(|t| t.connect_timeout()),
        "the override keeps the client's connect timeout"
    );
}

/// A stalled stream is retried with fresh signatures, then times out.
///
/// Why (#12677): a stalled attempt must end before its signature expires
/// and be retried with a new signature.
/// What: a listener accepts and never answers; the call must end with a
/// retryable `BedrockError::Timeout` after up to the SDK's 3 attempts, each
/// with its own `Authorization` header. Attempts are more than a second
/// apart, so a reused signature would show as a repeated header.
/// Test: this test.
#[tokio::test]
async fn stalled_stream_is_retried_with_fresh_signatures_then_times_out() {
    let (url, heads) = stalled_endpoint().await;
    let adapter = adapter_for(&url, SIGNING_ATTEMPT).await;

    let outcome = tokio::time::timeout(GUARD, adapter.chat_stream_with_fields(&request(), None))
        .await
        .expect("the attempt bound must end a stalled call");
    let err = match outcome {
        Ok(_) => panic!("a stalled endpoint must not open a stream"),
        Err(e) => e,
    };
    assert!(
        matches!(err, InferenceError::Bedrock(BedrockError::Timeout(_))),
        "{err:?}"
    );
    assert!(err.is_retryable(), "a timeout is retryable: {err:?}");
    assert!(
        err.to_string().contains("ConverseStream call failed"),
        "{err}"
    );

    let heads = heads.lock().expect("heads lock").clone();
    assert!(
        (2..=SDK_DEFAULT_ATTEMPTS).contains(&heads.len()),
        "retried, up to {SDK_DEFAULT_ATTEMPTS} attempts: {heads:?}"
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

/// A stalled unary call is not cut off by the stream bound.
///
/// Why (#12677): unary `Converse` answers only after the whole generation,
/// so a bound under the SigV4 window would cut off long, healthy calls.
/// What: against a stalled endpoint, a unary call is still pending after
/// three stream bounds and has made one attempt.
/// Test: this test.
#[tokio::test]
async fn stalled_unary_call_has_no_attempt_bound() {
    let (url, heads) = stalled_endpoint().await;
    let adapter = adapter_for(&url, TEST_ATTEMPT).await;

    let outcome =
        tokio::time::timeout(TEST_ATTEMPT * 6, adapter.chat_with_fields(&request(), None)).await;
    assert!(
        outcome.is_err(),
        "unary Converse must not be bounded: {outcome:?}"
    );
    assert_eq!(heads.lock().expect("heads lock").len(), 1, "no retry");
}

/// CRC-32 (IEEE), as the AWS event-stream framing uses.
fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// One event-stream frame carrying a `contentBlockDelta` with `text`.
fn delta_frame(text: &str) -> Vec<u8> {
    let mut headers = Vec::new();
    for (name, value) in [
        (":message-type", "event"),
        (":event-type", "contentBlockDelta"),
        (":content-type", "application/json"),
    ] {
        headers.push(name.len() as u8);
        headers.extend_from_slice(name.as_bytes());
        headers.push(7); // string
        headers.extend_from_slice(&(value.len() as u16).to_be_bytes());
        headers.extend_from_slice(value.as_bytes());
    }
    let payload = format!(r#"{{"contentBlockIndex":0,"delta":{{"text":"{text}"}}}}"#);
    let total = 12 + headers.len() + payload.len() + 4;
    let mut frame = Vec::with_capacity(total);
    frame.extend_from_slice(&(total as u32).to_be_bytes());
    frame.extend_from_slice(&(headers.len() as u32).to_be_bytes());
    let prelude_crc = crc32(&frame);
    frame.extend_from_slice(&prelude_crc.to_be_bytes());
    frame.extend_from_slice(&headers);
    frame.extend_from_slice(payload.as_bytes());
    let message_crc = crc32(&frame);
    frame.extend_from_slice(&message_crc.to_be_bytes());
    frame
}

/// A stream that is already open is not cut off by the attempt bound.
///
/// Why (#12677): the bound must cover reaching the response, not a long
/// healthy stream.
/// What: the endpoint answers 200 at once, waits three attempt bounds, then
/// sends one text delta; the stream must yield it after one request.
/// Test: this test.
#[tokio::test]
async fn open_stream_outlives_the_attempt_bound() {
    let (url, heads) = endpoint(|mut sock| async move {
        let head = "HTTP/1.1 200 OK\r\ncontent-type: application/vnd.amazon.eventstream\r\n\
                    transfer-encoding: chunked\r\n\r\n";
        let _ = sock.write_all(head.as_bytes()).await;
        tokio::time::sleep(TEST_ATTEMPT * 3).await;
        let frame = delta_frame("late");
        let mut chunk = format!("{:x}\r\n", frame.len()).into_bytes();
        chunk.extend_from_slice(&frame);
        chunk.extend_from_slice(b"\r\n0\r\n\r\n");
        let _ = sock.write_all(&chunk).await;
        let _ = sock.shutdown().await;
    })
    .await;
    let adapter = adapter_for(&url, TEST_ATTEMPT).await;

    let mut stream: ChatStream =
        tokio::time::timeout(GUARD, adapter.chat_stream_with_fields(&request(), None))
            .await
            .expect("headers arrive at once")
            .unwrap_or_else(|e| panic!("stream opens: {e:?}"));
    let first = tokio::time::timeout(GUARD, stream.next())
        .await
        .expect("the delta arrives");
    assert!(
        matches!(&first, Some(Ok(ChatStreamEvent::Delta(t))) if t == "late"),
        "{first:?}"
    );
    assert_eq!(heads.lock().expect("heads lock").len(), 1, "no retry");
}
