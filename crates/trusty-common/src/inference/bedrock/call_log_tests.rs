//! Tests for the per-call Bedrock log line (#14745).
//!
//! Why: the line must name the model, region, profile and AWS request id, and
//! must never carry prompt or answer text.
//! What: reads a request id off a built `SdkError`, maps each error kind to its
//! status, and drives both adapter entry points through the real SDK with a
//! credential provider that fails, capturing the log. No test reaches AWS.
//! Test: `request_id_is_read_from_a_service_error_response`,
//! `status_names_ok_or_the_error_kind`, `emit_writes_every_field`,
//! `each_send_logs_one_line_with_no_prompt_text`.

use std::io::Write;
use std::sync::{Arc, Mutex};

use aws_credential_types::provider::error::CredentialsError;
use aws_credential_types::provider::{ProvideCredentials, future};
use aws_sdk_bedrockruntime::Client as BedrockRuntimeClient;
use aws_sdk_bedrockruntime::config::http::HttpResponse;
use aws_sdk_bedrockruntime::config::retry::RetryConfig;
use aws_sdk_bedrockruntime::config::{BehaviorVersion, Region};
use aws_sdk_bedrockruntime::error::{ConnectorError, ErrorMetadata, SdkError};
use aws_sdk_bedrockruntime::operation::converse::{ConverseError, ConverseOutput};
use aws_smithy_types::body::SdkBody;

use super::BedrockAdapter;
use super::call_log::{CallLog, TARGET, request_id_of, status_of};
use crate::inference::adapter::InferenceAdapter;
use crate::inference::error::BedrockError;
use crate::inference::types::{ChatMessage, ChatRequest};

const MODEL: &str = "bedrock/us.anthropic.claude-sonnet-4-6";
const REGION: &str = "us-east-1";
const PROFILE: &str = "bedrock-dev";
/// Text that must never appear in a log line.
const SECRET_PROMPT: &str = "prompt-sentinel-7f3a";
const SECRET_SYSTEM: &str = "system-sentinel-91c2";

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

impl Sink {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().expect("sink lock")).into_owned()
    }
}

/// A thread-local INFO subscriber writing to the returned sink.
fn info_subscriber() -> (impl tracing::Subscriber + Send + Sync, Sink) {
    let sink = Sink::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(sink.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::INFO)
        .finish();
    (subscriber, sink)
}

#[test]
fn request_id_is_read_from_a_service_error_response() {
    let mut raw = HttpResponse::new(429_u16.try_into().expect("status"), SdkBody::empty());
    raw.headers_mut().insert("x-amzn-requestid", "req-0001");
    let meta = ErrorMetadata::builder().code("ThrottlingException").build();
    let sent: Result<ConverseOutput, _> =
        Err(SdkError::service_error(ConverseError::generic(meta), raw));
    assert_eq!(request_id_of(&sent).as_deref(), Some("req-0001"));

    // AWS never answered, so there is no request id.
    let unsent: Result<ConverseOutput, SdkError<ConverseError, HttpResponse>> = Err(
        SdkError::dispatch_failure(ConnectorError::io("connection refused".into())),
    );
    assert_eq!(request_id_of(&unsent), None);
}

#[test]
fn status_names_ok_or_the_error_kind() {
    let api = BedrockError::Api {
        status: 429,
        code: None,
        message: String::new(),
    };
    for (err, want) in [
        (None, "ok"),
        (Some(api), "api"),
        (Some(BedrockError::Transport(String::new())), "transport"),
        (
            Some(BedrockError::MissingCredential(String::new())),
            "missing_credential",
        ),
        (Some(BedrockError::Timeout(String::new())), "timeout"),
        (Some(BedrockError::Other(String::new())), "other"),
    ] {
        assert_eq!(status_of(err.as_ref()), want);
    }
}

#[test]
fn emit_writes_every_field() {
    let (subscriber, sink) = info_subscriber();
    let line = CallLog {
        operation: "Converse",
        model_id: "us.anthropic.claude-sonnet-4-6".to_owned(),
        region: REGION,
        aws_profile: Some(PROFILE),
        request_id: Some("req-0001".to_owned()),
        status: "ok",
        latency_ms: 42,
    };
    tracing::subscriber::with_default(subscriber, || line.emit());
    let text = sink.text();
    for field in [
        TARGET,
        "operation=Converse",
        "model_id=us.anthropic.claude-sonnet-4-6",
        "region=us-east-1",
        "aws_profile=bedrock-dev",
        "request_id=req-0001",
        "status=ok",
        "latency_ms=42",
    ] {
        assert!(text.contains(field), "missing {field}: {text}");
    }
}

/// A credential provider that never yields credentials.
#[derive(Debug)]
struct NoCredentials;

impl ProvideCredentials for NoCredentials {
    fn provide_credentials<'a>(&'a self) -> future::ProvideCredentials<'a>
    where
        Self: 'a,
    {
        future::ProvideCredentials::ready(Err(CredentialsError::not_loaded("test: none")))
    }
}

/// Both entry points log exactly one line each, at the send site, with the
/// wire model id and the declared profile, and no prompt or system text.
#[tokio::test]
async fn each_send_logs_one_line_with_no_prompt_text() {
    let config = aws_sdk_bedrockruntime::Config::builder()
        .behavior_version(BehaviorVersion::latest())
        .region(Region::new(REGION))
        .credentials_provider(NoCredentials)
        .retry_config(RetryConfig::disabled())
        .build();
    let adapter = BedrockAdapter::with_client(REGION, BedrockRuntimeClient::from_conf(config))
        .with_profile(Some(PROFILE));
    let request = ChatRequest::new(
        MODEL,
        vec![
            ChatMessage::system(SECRET_SYSTEM),
            ChatMessage::user(SECRET_PROMPT),
        ],
    );

    let (subscriber, sink) = info_subscriber();
    let guard = tracing::subscriber::set_default(subscriber);
    assert!(adapter.chat(&request).await.is_err());
    assert!(adapter.chat_stream(&request).await.is_err());
    drop(guard);

    let text = sink.text();
    let lines: Vec<&str> = text.lines().filter(|l| l.contains(TARGET)).collect();
    assert_eq!(lines.len(), 2, "{text}");
    for (line, operation) in lines.iter().zip(["Converse", "ConverseStream"]) {
        for field in [
            format!("operation={operation} "),
            "model_id=us.anthropic.claude-sonnet-4-6 ".to_owned(),
            "aws_profile=bedrock-dev ".to_owned(),
            "request_id=- ".to_owned(),
            "status=missing_credential ".to_owned(),
        ] {
            assert!(line.contains(&field), "missing {field}: {line}");
        }
    }
    assert!(!text.contains(SECRET_PROMPT), "prompt text logged: {text}");
    assert!(!text.contains(SECRET_SYSTEM), "system text logged: {text}");
}
