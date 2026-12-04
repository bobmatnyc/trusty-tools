//! Byte-stable Bedrock request bodies (#12661).
//!
//! Why: Bedrock's prompt cache (and Ergo's, which hashes the tool block ahead
//! of `system`) keys on the request bytes. Every `Document::Object` in the
//! request is a `HashMap` with a per-instance random hasher, so two builds of
//! the same logical request serialized their tool schemas and tool-use inputs
//! with different key orders and never hit the cache.
//! What: builds the same request through a fresh adapter and client several
//! times, captures the signed body at `read_before_transmit` (then aborts the
//! send, so nothing reaches the network), and asserts every capture is
//! byte-identical, that object keys come out sorted, and that `Content-Length`
//! matches the body. Covers both `Converse` and `ConverseStream`.
//! Test: `converse_body_is_byte_identical_across_builds`,
//! `converse_stream_body_is_byte_identical_across_builds`,
//! `canonical_json_sorts_nested_keys_and_keeps_scalars_verbatim`,
//! `non_json_body_passes_through_untouched_with_a_warning`,
//! `streaming_body_passes_through_untouched_with_a_warning`.

use std::sync::{Arc, Mutex};

use std::io::Write;

use aws_sdk_bedrockruntime::config::http::HttpRequest;
use aws_sdk_bedrockruntime::config::interceptors::BeforeTransmitInterceptorContextRef;
use aws_sdk_bedrockruntime::config::{
    BehaviorVersion, ConfigBag, Credentials, Intercept, Region, RuntimeComponents,
};
use aws_smithy_types::body::SdkBody;
use serde_json::{Value, json};

use super::BedrockAdapter;
use super::canonical_body::{canonical_json, canonicalize_request};
use crate::inference::types::{
    ChatMessage, ChatRequest, FunctionCall, FunctionDefinition, ToolCall, ToolDefinition,
};

/// How many independent builds each test compares.
const BUILDS: usize = 6;

/// One captured request: its body bytes and its `Content-Length` header.
#[derive(Debug, Clone)]
struct Captured {
    body: Vec<u8>,
    content_length: Option<String>,
}

/// Records the outgoing request, then fails the attempt so the send stops
/// before transmit.
#[derive(Debug, Clone, Default)]
struct CaptureBody {
    seen: Arc<Mutex<Vec<Captured>>>,
}

impl Intercept for CaptureBody {
    fn name(&self) -> &'static str {
        "CaptureBody"
    }

    fn read_before_transmit(
        &self,
        context: &BeforeTransmitInterceptorContextRef<'_>,
        _runtime_components: &RuntimeComponents,
        _cfg: &mut ConfigBag,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let request = context.request();
        let captured = Captured {
            body: request.body().bytes().unwrap_or_default().to_vec(),
            content_length: request.headers().get("content-length").map(str::to_owned),
        };
        self.seen.lock().expect("capture lock").push(captured);
        Err("captured; stop before transmit".into())
    }
}

/// A fresh adapter over a fresh client with static test credentials and the
/// capture interceptor.
fn capturing_adapter() -> (BedrockAdapter, CaptureBody) {
    let capture = CaptureBody::default();
    let conf = aws_sdk_bedrockruntime::Config::builder()
        .behavior_version(BehaviorVersion::latest())
        .region(Region::new("us-east-1"))
        .credentials_provider(Credentials::new("AKIDTEST", "secret", None, None, "test"))
        .interceptor(capture.clone())
        .build();
    let client = aws_sdk_bedrockruntime::Client::from_conf(conf);
    (BedrockAdapter::with_client("us-east-1", client), capture)
}

/// Nine top-level schema keys, nested objects with eight-plus keys each.
fn wide_schema() -> Value {
    json!({
        "type": "object",
        "title": "kilo",
        "description": "lima",
        "additionalProperties": false,
        "required": ["alpha", "bravo"],
        "$schema": "http://json-schema.org/draft-07/schema#",
        "examples": [{"zulu": 1, "yankee": 2, "xray": 3}],
        "default": {},
        "properties": {
            "alpha": {"type": "string", "description": "a", "minLength": 1, "maxLength": 9, "pattern": "^a", "format": "uri", "default": "a1", "examples": ["a2"]},
            "bravo": {"type": "integer", "description": "b", "minimum": 0, "maximum": 100, "multipleOf": 5, "default": 10, "exclusiveMinimum": -1, "examples": [15]},
            "charlie": {
                "type": "object",
                "properties": {
                    "delta": {"type": "string"},
                    "echo": {"type": "number"},
                    "foxtrot": {"type": "boolean"},
                    "golf": {"type": "array", "items": {"type": "string", "enum": ["h", "i"]}},
                    "hotel": {"type": "null"},
                    "india": {"type": "string"},
                    "juliet": {"type": "string"},
                    "mike": {"type": "string"}
                },
                "required": ["delta"],
                "additionalProperties": true
            },
            "november": {"type": "string"},
            "oscar": {"type": "string"},
            "papa": {"type": "string"},
            "quebec": {"type": "string"},
            "romeo": {"type": "string"}
        }
    })
}

/// A request with a wide tool schema, a replayed tool-use input with nested
/// eight-plus-key objects, and its tool result.
fn wide_request() -> ChatRequest {
    let args = json!({
        "sierra": 1, "tango": "t", "uniform": true, "victor": null,
        "whiskey": [1, 2, {"b": 1, "a": 2, "d": 3, "c": 4, "f": 5, "e": 6, "h": 7, "g": 8}],
        "xenon": {"k8": 8, "k1": 1, "k7": 7, "k2": 2, "k6": 6, "k3": 3, "k5": 5, "k4": 4},
        "yttrium": 2.5, "zinc": "z"
    });
    ChatRequest {
        model: "us.anthropic.claude-sonnet-4-6".into(),
        messages: vec![
            ChatMessage::system("you are helpful"),
            ChatMessage::user("look it up"),
            ChatMessage {
                images: vec![],
                role: "assistant".into(),
                content: None,
                tool_calls: Some(vec![ToolCall {
                    id: "call_1".into(),
                    kind: "function".into(),
                    function: FunctionCall {
                        name: "lookup".into(),
                        arguments: args.to_string(),
                    },
                }]),
                tool_call_id: None,
                name: None,
                cache_control: None,
                reasoning: Vec::new(),
            },
            ChatMessage::tool_result("call_1", "lookup", "found"),
        ],
        temperature: Some(0.0),
        max_tokens: Some(256),
        tools: Some(vec![ToolDefinition::function(FunctionDefinition {
            name: "lookup".into(),
            description: Some("Look something up".into()),
            parameters: Some(wide_schema()),
            cache_control: None,
        })]),
        tool_choice: None,
        stop: None,
        usage: None,
        response_schema: None,
    }
}

/// `additionalModelRequestFields` with eight keys — the third Document field.
fn wide_fields() -> Value {
    json!({"f8": 8, "f1": 1, "f7": 7, "f2": 2, "f6": 6, "f3": 3, "f5": 5, "f4": 4})
}

/// Assert every capture is byte-identical, keys come out sorted, and the
/// header length matches the body.
fn assert_stable(bodies: &[Captured]) {
    assert_eq!(bodies.len(), BUILDS, "one capture per build");
    let first = &bodies[0];
    let text = String::from_utf8(first.body.clone()).expect("utf-8 body");
    for (i, other) in bodies.iter().enumerate().skip(1) {
        assert!(
            other.body == first.body,
            "build {i} body differs from build 0:\n0: {text}\n{i}: {}",
            String::from_utf8_lossy(&other.body)
        );
    }
    for captured in bodies {
        assert_eq!(
            captured.content_length.as_deref(),
            Some(captured.body.len().to_string().as_str()),
            "Content-Length must match the body sent"
        );
    }
    // Keys at each level, in sorted order: schema properties, a nested schema
    // object, the tool-use input, a nested input object, and the extra fields.
    for keys in [
        &[
            "\"alpha\":",
            "\"bravo\":",
            "\"charlie\":",
            "\"november\":",
            "\"oscar\":",
            "\"papa\":",
            "\"quebec\":",
            "\"romeo\":",
        ][..],
        &[
            "\"delta\":",
            "\"echo\":",
            "\"foxtrot\":",
            "\"golf\":",
            "\"hotel\":",
            "\"india\":",
            "\"juliet\":",
            "\"mike\":",
        ],
        &[
            "\"sierra\":",
            "\"tango\":",
            "\"uniform\":",
            "\"victor\":",
            "\"whiskey\":",
            "\"xenon\":",
            "\"yttrium\":",
            "\"zinc\":",
        ],
        &[
            "\"k1\":", "\"k2\":", "\"k3\":", "\"k4\":", "\"k5\":", "\"k6\":", "\"k7\":", "\"k8\":",
        ],
        &[
            "\"f1\":", "\"f2\":", "\"f3\":", "\"f4\":", "\"f5\":", "\"f6\":", "\"f7\":", "\"f8\":",
        ],
    ] {
        let positions: Vec<usize> = keys
            .iter()
            .map(|k| {
                text.find(k)
                    .unwrap_or_else(|| panic!("{k} missing from body: {text}"))
            })
            .collect();
        assert!(
            positions.windows(2).all(|w| w[0] < w[1]),
            "keys {keys:?} not in sorted order (positions {positions:?}): {text}"
        );
    }
}

/// #12661: the unary `Converse` body is byte-identical across independent
/// builds, so the prompt cache can hit.
#[tokio::test]
async fn converse_body_is_byte_identical_across_builds() {
    let request = wide_request();
    let fields = wide_fields();
    let mut bodies = Vec::new();
    for _ in 0..BUILDS {
        let (adapter, capture) = capturing_adapter();
        let result = adapter.chat_with_fields(&request, Some(&fields)).await;
        assert!(result.is_err(), "the capture interceptor aborts the send");
        let seen = capture.seen.lock().expect("capture lock");
        bodies.push(seen.first().cloned().expect("a captured request"));
    }
    assert_stable(&bodies);
}

/// #12661: the `ConverseStream` body is byte-identical across independent
/// builds.
#[tokio::test]
async fn converse_stream_body_is_byte_identical_across_builds() {
    let request = wide_request();
    let fields = wide_fields();
    let mut bodies = Vec::new();
    for _ in 0..BUILDS {
        let (adapter, capture) = capturing_adapter();
        let result = adapter
            .chat_stream_with_fields(&request, Some(&fields))
            .await;
        assert!(result.is_err(), "the capture interceptor aborts the send");
        let seen = capture.seen.lock().expect("capture lock");
        bodies.push(seen.first().cloned().expect("a captured request"));
    }
    assert_stable(&bodies);
}

/// #12661: `canonical_json` sorts keys at every depth, keeps array order, and
/// copies scalar text (number forms, string escapes) unchanged.
#[test]
fn canonical_json_sorts_nested_keys_and_keeps_scalars_verbatim() {
    let input = br#"{"b":[{"z":1,"y":2},3],"a":{"d":1.50,"c":"\/\n"},"e":-0.0,"c":1e300}"#;
    let out = canonical_json(input).expect("valid JSON");
    assert_eq!(
        String::from_utf8(out).expect("utf-8"),
        r#"{"a":{"c":"\/\n","d":1.50},"b":[{"y":2,"z":1},3],"c":1e300,"e":-0.0}"#
    );
    assert!(canonical_json(b"{not json").is_err());
}

/// Collects log output written by a thread-local subscriber.
#[derive(Clone, Default)]
struct Sink(Arc<Mutex<Vec<u8>>>);

impl Write for Sink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("sink lock").extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Sink {
    type Writer = Sink;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// Run `f` under a thread-local WARN subscriber; return its result and the log text.
fn capture_logs<R>(f: impl FnOnce() -> R) -> (R, String) {
    let sink = Sink::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(sink.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::WARN)
        .finish();
    let out = tracing::subscriber::with_default(subscriber, f);
    let text = String::from_utf8_lossy(&sink.0.lock().expect("sink lock")).into_owned();
    (out, text)
}

/// A request carrying `body` and a sentinel `Content-Length` of 8.
fn request_with(body: SdkBody) -> HttpRequest {
    let mut request = HttpRequest::new(body);
    request.headers_mut().insert("content-length", "8");
    request
}

/// #12661: a body that is not JSON is sent as is (same bytes, same
/// `Content-Length`) and the skip is logged, never an error.
#[test]
fn non_json_body_passes_through_untouched_with_a_warning() {
    let mut request = request_with(SdkBody::from("not json"));
    let (result, logs) = capture_logs(|| canonicalize_request(&mut request));
    assert!(result.is_ok(), "pass-through is not an error: {result:?}");
    assert_eq!(request.body().bytes(), Some(&b"not json"[..]));
    assert_eq!(request.headers().get("content-length"), Some("8"));
    assert_eq!(request.headers().len(), 1, "no header added");
    assert!(
        logs.contains("WARN") && logs.contains("is not JSON"),
        "{logs}"
    );
}

/// #12661: a body with no in-memory bytes (a stream) is sent as is and the
/// skip is logged, never an error.
#[test]
fn streaming_body_passes_through_untouched_with_a_warning() {
    let mut request = request_with(SdkBody::taken());
    let (result, logs) = capture_logs(|| canonicalize_request(&mut request));
    assert!(result.is_ok(), "pass-through is not an error: {result:?}");
    assert!(
        request.body().bytes().is_none(),
        "body still has no in-memory bytes"
    );
    assert_eq!(request.headers().get("content-length"), Some("8"));
    assert_eq!(request.headers().len(), 1, "no header added");
    assert!(
        logs.contains("WARN") && logs.contains("not in memory"),
        "{logs}"
    );
}
