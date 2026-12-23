//! Tests for the AWS SDK log floor (#12726).

use std::sync::{Arc, Mutex};

use super::*;

/// Fake key-id-shaped strings, assembled at runtime so no literal key id sits
/// in the source for a secret scanner to flag.
fn fake_key_ids() -> [String; 2] {
    [
        format!("{}{}", "AKIA", "ZZZZFAKEKEYID000"),
        format!("{}{}", "ASIA", "ZZZZFAKEKEYID000"),
    ]
}

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .map_err(|_| std::io::Error::other("capture poisoned"))?
            .write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Capture {
    type Writer = Capture;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// Run `emit` under a thread-local fmt subscriber built from tcode's filter
/// for `spec`, and return everything it wrote.
fn capture_with(spec: &str, emit: impl FnOnce()) -> String {
    let capture = Capture::default();
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter(filter_for_spec(Some(spec)))
        .with_writer(capture.clone())
        .with_ansi(false)
        .finish();
    tracing::subscriber::with_default(subscriber, emit);
    let bytes = capture.0.lock().map(|b| b.clone()).unwrap_or_default();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn has_key_id_pattern(out: &str) -> bool {
    out.contains("AKIA") || out.contains("ASIA")
}

#[test]
fn info_filter_suppresses_aws_config_info_and_key_id() {
    let [akia, asia] = fake_key_ids();
    let out = capture_with("info", || {
        tracing::info!(target: "aws_config::profile::credentials", access_key_id = %akia, "loaded credentials");
        tracing::info!(target: "aws_config::profile::credentials", access_key_id = %asia, "loaded credentials");
        tracing::info!(target: "trusty_code::probe", "control line");
    });
    assert!(out.contains("control line"), "capture saw nothing: {out}");
    assert!(
        !out.contains("loaded credentials"),
        "aws_config info leaked: {out}"
    );
    assert!(!has_key_id_pattern(&out), "key id pattern in output: {out}");
}

#[test]
fn debug_filter_keeps_every_aws_target_at_warn() {
    let [akia, _] = fake_key_ids();
    let out = capture_with("debug", || {
        tracing::info!(target: "aws_config::profile::credentials", key = %akia, "cfg");
        tracing::debug!(target: "aws_sigv4::http_request::sign", key = %akia, "sig");
        tracing::debug!(target: "aws_smithy_runtime::client::identity", key = %akia, "smithy");
        tracing::debug!(target: "aws_sdk_bedrockruntime::client", key = %akia, "sdk");
        tracing::info!(target: "aws_credential_types::provider", key = %akia, "creds");
        tracing::warn!(target: "aws_config::imds", "aws warn kept");
        tracing::debug!(target: "trusty_code::probe", "debug control");
    });
    assert!(out.contains("debug control"), "{out}");
    assert!(out.contains("aws warn kept"), "warn must still pass: {out}");
    assert!(!has_key_id_pattern(&out), "key id pattern in output: {out}");
}

#[test]
fn floor_never_raises_a_quieter_spec() {
    let out = capture_with("error", || {
        tracing::warn!(target: "aws_config::imds", "aws warn");
    });
    assert!(!out.contains("aws warn"), "floor raised verbosity: {out}");
    let out = capture_with("trusty_code=debug", || {
        tracing::warn!(target: "aws_config::imds", "aws warn");
    });
    assert!(
        !out.contains("aws warn"),
        "floor enabled an off target: {out}"
    );
}

#[test]
fn explicit_target_directive_lowers_the_floor() {
    let out = capture_with("info,aws_config=debug", || {
        tracing::info!(target: "aws_config::profile::credentials", "explicit opt-in");
    });
    assert!(
        out.contains("explicit opt-in"),
        "explicit directive ignored: {out}"
    );
}

/// Table: (spec, aws_config INFO passes, override warning expected).
#[test]
fn spec_table_floor_and_override_warning() {
    let [akia, _] = fake_key_ids();
    let cases: &[(&str, bool, bool)] = &[
        ("aws_config=not_a_level", false, false),
        ("", false, false),
        ("=debug", false, false),
        ("aws=trace", false, false),
        ("aws_config=debug", true, true),
    ];
    for &(spec, passes, warns) in cases {
        let (filter, warning) = build_filter(Some(spec));
        assert_eq!(
            warning.is_some(),
            warns,
            "spec {spec:?}: warning {warning:?}"
        );
        if let Some(text) = &warning {
            assert!(text.contains("aws_config"), "spec {spec:?}: {text}");
            assert!(!has_key_id_pattern(text), "spec {spec:?}: {text}");
        }
        let capture = Capture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(capture.clone())
            .with_ansi(false)
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!(target: "aws_config::profile::credentials", key = %akia, "table probe");
        });
        let bytes = capture.0.lock().map(|b| b.clone()).unwrap_or_default();
        let out = String::from_utf8_lossy(&bytes);
        assert_eq!(out.contains("table probe"), passes, "spec {spec:?}: {out}");
    }
}
