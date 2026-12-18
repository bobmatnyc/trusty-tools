//! A micro run against a local stand-in for Amazon Bedrock (#13775).
//!
//! Why: the Bedrock client, its endpoint setting and its wire format are only
//! proven when the real `tcode` binary sends real requests somewhere.
//! What: the child gets `AWS_ENDPOINT_URL_BEDROCK_RUNTIME` for a loopback
//! server, placeholder keys and nothing else that names a provider. One test
//! plays a whole conversation, one refuses the first call. Nothing reaches AWS.
//! Test: each function is its own test case.

use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::support;

const MODEL: &str = "us.anthropic.claude-sonnet-4-5";

/// The CRC-32 of the event-stream format (the zlib one).
fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0_u32, |crc, byte| {
        (0..8).fold(crc ^ u32::from(*byte), |crc, _| {
            (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg())
        })
    })
}

/// One `application/vnd.amazon.eventstream` frame of type `event`.
///
/// Layout: total length, header length, CRC of those two, headers, payload,
/// CRC of everything before it. A string header is a length byte, the name,
/// type 7, a two-byte length and the value.
fn frame(event: &str, payload: &Value) -> Vec<u8> {
    let mut headers = Vec::new();
    for (name, value) in [
        (":message-type", "event"),
        (":event-type", event),
        (":content-type", "application/json"),
    ] {
        headers.push(name.len() as u8);
        headers.extend(name.as_bytes());
        headers.push(7);
        headers.extend((value.len() as u16).to_be_bytes());
        headers.extend(value.as_bytes());
    }
    let payload = payload.to_string();
    let total = 12 + headers.len() + payload.len() + 4;
    let mut out = Vec::with_capacity(total);
    out.extend((total as u32).to_be_bytes());
    out.extend((headers.len() as u32).to_be_bytes());
    out.extend(crc32(&out).to_be_bytes());
    out.extend(headers);
    out.extend(payload.as_bytes());
    out.extend(crc32(&out).to_be_bytes());
    out
}

/// A whole streamed reply: the given block events, then the stop and the usage.
fn reply(blocks: &[(&str, Value)], stop: &str) -> ResponseTemplate {
    let mut body = frame("messageStart", &json!({"role": "assistant"}));
    for (event, payload) in blocks {
        body.extend(frame(event, payload));
    }
    body.extend(frame("contentBlockStop", &json!({"contentBlockIndex": 0})));
    body.extend(frame("messageStop", &json!({"stopReason": stop})));
    body.extend(frame(
        "metadata",
        &json!({
            "usage": {"inputTokens": 300, "outputTokens": 20, "totalTokens": 320},
            "metrics": {"latencyMs": 1}
        }),
    ));
    ResponseTemplate::new(200).set_body_raw(body, "application/vnd.amazon.eventstream")
}

/// Run one micro task on Bedrock against `server`.
async fn run(server: &MockServer) -> std::process::Output {
    let endpoint = server.uri();
    tokio::task::spawn_blocking(move || {
        let project = support::project_with_agents();
        // The child's environment is cleared: no provider key, a clean HOME.
        let mut cmd = support::tcode_command();
        cmd.args(["run-task", "python-engineer", "say hi", "--mode", "micro"])
            .args(["--pm-model", &format!("bedrock/{MODEL}")])
            .args(["--pm-provider", "bedrock", "--timeout-seconds", "60"])
            .args(["--project", &project.path().display().to_string()])
            .env("AWS_ENDPOINT_URL_BEDROCK_RUNTIME", endpoint)
            .env("AWS_REGION", "us-east-1")
            .env("AWS_ACCESS_KEY_ID", "placeholder")
            .env("AWS_SECRET_ACCESS_KEY", "placeholder")
            .env("NO_PROXY", "127.0.0.1,localhost")
            .output()
            .expect("spawn tcode run-task")
    })
    .await
    .expect("the run ends")
}

/// The bodies of every request, each checked to be a stream call for [`MODEL`].
async fn bodies(server: &MockServer) -> Vec<Value> {
    let requests = server.received_requests().await.expect("recorded requests");
    requests
        .iter()
        .map(|request| {
            assert_eq!(
                request.url.path(),
                format!("/model/{MODEL}/converse-stream")
            );
            serde_json::from_slice(&request.body).expect("a JSON body")
        })
        .collect()
}

/// How many `cachePoint` blocks `value` holds at any depth.
fn cache_points(value: &Value) -> usize {
    match value {
        Value::Object(map) => map
            .iter()
            .map(|(key, value)| usize::from(key == "cachePoint") + cache_points(value))
            .sum(),
        Value::Array(items) => items.iter().map(cache_points).sum(),
        _ => 0,
    }
}

/// Every `key` block in the messages of a Converse body.
fn blocks<'a>(body: &'a Value, key: &str) -> Vec<&'a Value> {
    let messages = body["messages"].as_array().expect("messages");
    messages
        .iter()
        .flat_map(|message| message["content"].as_array().expect("content"))
        .filter_map(|block| block.get(key))
        .collect()
}

/// One bash round trip and a plain final reply through the real Bedrock client.
///
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_micro_run_completes_a_bash_round_trip_on_bedrock() {
    let server = MockServer::start().await;
    let url = format!("/model/{MODEL}/converse-stream");
    let input = json!({"command": "echo from-the-shell"}).to_string();
    let call = [
        (
            "contentBlockStart",
            json!({
                "contentBlockIndex": 0,
                "start": {"toolUse": {"toolUseId": "tool-1", "name": "bash"}}
            }),
        ),
        (
            "contentBlockDelta",
            json!({"contentBlockIndex": 0, "delta": {"toolUse": {"input": input}}}),
        ),
    ];
    let text = [(
        "contentBlockDelta",
        json!({"contentBlockIndex": 0, "delta": {"text": "All done."}}),
    )];
    Mock::given(method("POST"))
        .and(path(url.clone()))
        .respond_with(reply(&call, "tool_use"))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(url))
        .respond_with(reply(&text, "end_turn"))
        .mount(&server)
        .await;

    let output = run(&server).await;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stdout.contains("status=finished"), "{stdout}\n{stderr}");
    let bodies = bodies(&server).await;
    assert_eq!(bodies.len(), 2, "{stdout}\n{stderr}");
    for body in &bodies {
        let tools = body["toolConfig"]["tools"].as_array().expect("tools");
        let specs: Vec<_> = tools.iter().filter_map(|t| t.get("toolSpec")).collect();
        assert_eq!(specs.len(), 1, "{body}");
        assert_eq!(specs[0]["name"], "bash");
        let points = cache_points(body);
        assert!((1..=4).contains(&points), "{points} cache points: {body}");
    }
    let second = &bodies[1];
    let (uses, results) = (blocks(second, "toolUse"), blocks(second, "toolResult"));
    assert_eq!((uses.len(), results.len()), (1, 1), "{second}");
    assert_eq!(uses[0]["toolUseId"], "tool-1");
    assert_eq!(results[0]["toolUseId"], "tool-1");
    let result = results[0]["content"][0]["text"].as_str().expect("text");
    assert!(result.contains("from-the-shell"), "{result}");
    let line = result.lines().last().unwrap_or_default();
    assert!(line.starts_with("[tcode] Turn 1 ended"), "{result}");
    assert!(stdout.contains("of 200000 tokens"), "{stdout}");
    assert!(stdout.contains("of 60 s"), "{stdout}");
}

/// Control: a refused call is one request to the stand-in and a readable
/// failure.
///
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_bedrock_call_is_one_request_and_a_readable_failure() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(403)
                .insert_header("x-amzn-errortype", "AccessDeniedException")
                .set_body_json(json!({"message": "spending limit reached"})),
        )
        .mount(&server)
        .await;

    let output = run(&server).await;

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!output.status.success(), "{stdout}");
    assert!(stdout.contains("status=failed"), "{stdout}");
    assert!(stdout.contains("spending limit reached"), "{stdout}");
    assert_eq!(bodies(&server).await.len(), 1);
}
