//! The MCP interface: the handler in process, and `trusty-markdown mcp`.

mod common;

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use common::{SJIS_CSV, SJIS_TABLE, no_worker, write};
use serde_json::{Value, json};
use trusty_markdown::mcp::{Server, TOOL};
use trusty_markdown::roots::Roots;
use trusty_markdown::{MarkdownConverter, Options};
use trusty_mcp::Request;

const BIN: &str = env!("CARGO_BIN_EXE_trusty-markdown");

/// `dir/root` (the allowed root) with `in.csv`, and `dir/secret.txt` outside it.
fn layout(dir: &Path) -> PathBuf {
    let root = dir.join("root");
    std::fs::create_dir(&root).unwrap();
    write(&root, "in.csv", SJIS_CSV);
    write(dir, "secret.txt", b"outside");
    root
}

fn server(root: &Path, worker: &Path) -> Server {
    let mut options = Options::default();
    options.convert.worker = Some(worker.to_path_buf());
    Server::new(
        MarkdownConverter::new(&options),
        Roots::new(&[root.to_path_buf()]).unwrap(),
    )
}

fn req(id: i64, method: &str, params: Value) -> Request {
    serde_json::from_value(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
        .unwrap()
}

/// Calls the tool on `path`; returns (text, isError).
fn convert(s: &Server, path: &str) -> (String, bool) {
    let r = s.handle(req(
        1,
        "tools/call",
        json!({"name": TOOL, "arguments": {"path": path}}),
    ));
    let result = r.result.expect("a tool result");
    (
        result["content"][0]["text"].as_str().unwrap().to_string(),
        result["isError"].as_bool().unwrap(),
    )
}

#[test]
fn initialize_and_tool_list_state_the_roots_and_no_network_tool() {
    let dir = tempfile::tempdir().unwrap();
    let root = layout(dir.path());
    let s = server(&root, &no_worker(dir.path()));
    let real = root.canonicalize().unwrap().display().to_string();
    let init = s.handle(req(1, "initialize", json!({}))).result.unwrap();
    assert_eq!(init["serverInfo"]["allowed_roots"], json!([real]));
    let tools = s.handle(req(2, "tools/list", json!({}))).result.unwrap();
    let tools = tools["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1, "one tool only: {tools:?}");
    assert_eq!(tools[0]["name"], TOOL);
    assert!(tools[0]["description"].as_str().unwrap().contains(&real));
    assert_eq!(
        tools[0]["inputSchema"]["properties"]
            .as_object()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        ["format", "path"]
    );
    let fetch = s.handle(req(
        3,
        "tools/call",
        json!({"name": "fetch", "arguments": {}}),
    ));
    assert!(fetch.error.is_some());
}

#[test]
fn paths_inside_the_root_convert() {
    let dir = tempfile::tempdir().unwrap();
    let root = layout(dir.path());
    let s = server(&root, &no_worker(dir.path()));
    assert_eq!(convert(&s, "in.csv"), (SJIS_TABLE.to_string(), false));
    let abs = root.join("in.csv");
    assert_eq!(convert(&s, abs.to_str().unwrap()).0, SJIS_TABLE);
}

#[test]
fn paths_outside_the_root_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let root = layout(dir.path());
    let s = server(&root, &no_worker(dir.path()));
    let secret = dir.path().join("secret.txt");
    #[allow(unused_mut)]
    let mut cases = vec![
        "../secret.txt".to_string(),
        secret.to_str().unwrap().to_string(),
    ];
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&secret, root.join("link.txt")).unwrap();
        std::os::unix::fs::symlink(dir.path(), root.join("up")).unwrap();
        cases.push("link.txt".into());
        cases.push("up/secret.txt".into());
    }
    for path in cases {
        let (text, is_error) = convert(&s, &path);
        assert!(is_error, "{path}: {text}");
        assert!(text.starts_with("outside_root: "), "{path}: {text}");
        assert!(
            !text.contains("outside\n") && text != "outside",
            "{path}: leaked"
        );
    }
    let (text, is_error) = convert(&s, "https://example.com/a.pdf");
    assert!(is_error && text.starts_with("not_found: "), "{text}");
}

// #13950 review: the MCP read is capped at the configured size limit.
#[test]
fn mcp_read_stops_at_the_size_limit() {
    let dir = tempfile::tempdir().unwrap();
    let root = layout(dir.path());
    write(&root, "big.txt", b"12345");
    write(&root, "ok.txt", b"1234");
    let mut options = Options {
        max_input_bytes: 4,
        ..Options::default()
    };
    options.convert.worker = Some(no_worker(dir.path()));
    let s = Server::new(
        MarkdownConverter::new(&options),
        Roots::new(std::slice::from_ref(&root)).unwrap(),
    );
    let (text, is_error) = convert(&s, "big.txt");
    assert!(is_error, "{text}");
    assert!(text.starts_with("too_large: "), "{text}");
    assert_eq!(convert(&s, "ok.txt"), ("1234".to_string(), false));
}

// #13950: a CSV table over the output limit is a tool error.
#[test]
fn mcp_csv_over_the_output_limit_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let root = layout(dir.path());
    let csv = format!("{}{}\n", "a\n".repeat(100), ",".repeat(200));
    write(&root, "wide.csv", csv.as_bytes());
    let mut options = Options::default();
    options.convert.max_output_bytes = 4096;
    let s = Server::new(
        MarkdownConverter::new(&options),
        Roots::new(std::slice::from_ref(&root)).unwrap(),
    );
    let (text, is_error) = convert(&s, "wide.csv");
    assert!(is_error, "converted to {} bytes", text.len());
    assert!(text.starts_with("output_too_large: "), "{text}");
}

#[test]
fn notifications_get_no_answer_and_bad_calls_are_errors() {
    let dir = tempfile::tempdir().unwrap();
    let root = layout(dir.path());
    let s = server(&root, &no_worker(dir.path()));
    let note: Request =
        serde_json::from_value(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .unwrap();
    assert!(s.handle(note).suppress);
    let missing = s.handle(req(4, "tools/call", json!({"name": TOOL, "arguments": {}})));
    assert!(missing.error.is_some());
    let bad = s.handle(req(
        5,
        "tools/call",
        json!({"name": TOOL, "arguments": {"path": "in.csv", "format": "exe"}}),
    ));
    assert!(bad.error.is_some());
    assert!(
        s.handle(req(6, "resources/read", json!({})))
            .error
            .is_some()
    );
}

#[cfg(feature = "worker-tests")] // #13950 review: never a pass without running; see tests/common
#[test]
fn worker_formats_convert_inside_the_root() {
    let w = common::worker();
    let dir = tempfile::tempdir().unwrap();
    let root = layout(dir.path());
    for ext in ["pdf", "docx", "pptx", "html"] {
        std::fs::copy(common::survey(ext), root.join(format!("survey.{ext}"))).unwrap();
    }
    let s = server(&root, &w);
    for ext in ["pdf", "docx", "pptx", "html"] {
        let (md, is_error) = convert(&s, &format!("survey.{ext}"));
        assert!(!is_error, "{ext}: {md}");
        assert!(md.contains(common::SURVEY_TEXT[0]), "{ext}: {md}");
    }
}

/// #14355: both interfaces give the page's own content, byte for byte.
#[cfg(feature = "worker-tests")]
#[test]
fn html_content_is_the_same_from_the_cli_and_the_server() {
    let w = common::worker();
    let dir = tempfile::tempdir().unwrap();
    let root = layout(dir.path());
    let page = root.join("page.html");
    std::fs::write(
        &page,
        "<html><head><title>T</title><meta name=\"author\" content=\"Ann\">\
         <link rel=\"canonical\" href=\"https://example.com/c\">\
         <base href=\"https://example.com/\"></head><body><h1>H</h1>\
         <pre>name: x\n---\ntitle\n===\n# end</pre></body></html>",
    )
    .unwrap();
    let want = "# H\n\n```\nname: x\n---\ntitle\n===\n# end\n```\n";
    let (md, is_error) = convert(&server(&root, &w), "page.html");
    assert!(!is_error, "{md}");
    assert_eq!(md, want, "mcp");
    let out = Command::new(BIN)
        .arg(&page)
        .arg("--worker")
        .arg(&w)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(String::from_utf8(out.stdout).unwrap(), want, "cli");
}

#[test]
fn stdio_server_answers_over_a_pipe() {
    let dir = tempfile::tempdir().unwrap();
    let root = layout(dir.path());
    let mut child = Command::new(BIN)
        .arg("mcp")
        .arg("--root")
        .arg(&root)
        .arg("--worker")
        .arg(no_worker(dir.path()))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut ask = |line: Value| -> Value {
        writeln!(stdin, "{line}").unwrap();
        stdin.flush().unwrap();
        let mut answer = String::new();
        out.read_line(&mut answer).unwrap();
        serde_json::from_str(&answer).unwrap()
    };
    let init = ask(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}));
    let real = root.canonicalize().unwrap().display().to_string();
    assert_eq!(init["result"]["serverInfo"]["allowed_roots"], json!([real]));
    let call = ask(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": {"name": TOOL, "arguments": {"path": "in.csv"}}}));
    assert_eq!(call["result"]["content"][0]["text"], SJIS_TABLE);
    let call = ask(json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
        "params": {"name": TOOL, "arguments": {"path": "../secret.txt"}}}));
    assert_eq!(call["result"]["isError"], true);
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(err.contains(&format!("allowed root {real}")), "{err}");
}

#[test]
fn stdio_server_with_no_worker_names_the_install_command() {
    // #13967: only trusty-markdown installed, served over a pipe.
    let dir = tempfile::tempdir().unwrap();
    let root = layout(dir.path());
    std::fs::copy(common::survey("pdf"), root.join("survey.pdf")).unwrap();
    let mut child = common::without_any_worker(dir.path())
        .arg("mcp")
        .arg("--root")
        .arg(&root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let line = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": TOOL, "arguments": {"path": "survey.pdf"}}});
    writeln!(stdin, "{line}").unwrap();
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    let answer: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(answer["result"]["isError"], true, "{answer}");
    let text = answer["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.starts_with("worker_missing: "), "{text}");
    assert!(text.contains(common::INSTALL), "{text}");
}

#[test]
fn stdio_server_refuses_a_missing_root() {
    let dir = tempfile::tempdir().unwrap();
    let output = Command::new(BIN)
        .arg("mcp")
        .arg("--root")
        .arg(dir.path().join("absent"))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("allowed root"));
}

/// #14382: over the server's option a call is an error naming the limit, and
/// the next call converts.
#[cfg(unix)]
#[test]
fn the_memory_limit_reaches_the_servers_worker_and_names_itself() {
    let dir = tempfile::tempdir().unwrap();
    for (name, body) in [
        ("over.html", "limit"),
        ("deep.html", "deep"),
        ("next.html", "setting"),
    ] {
        write(dir.path(), name, body.as_bytes());
    }
    let mut child = Command::new(BIN)
        .args(["mcp", "--memory-limit-mb", "7", "--root"])
        .arg(dir.path())
        .arg("--worker")
        .arg(common::stand_in())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut call = |path: &str| -> (String, Value) {
        let ask = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": TOOL, "arguments": {"path": path}}});
        writeln!(stdin, "{ask}").unwrap();
        let mut answer = String::new();
        out.read_line(&mut answer).unwrap();
        let result = serde_json::from_str::<Value>(&answer).unwrap()["result"].take();
        let text = result["content"][0]["text"].as_str().unwrap();
        (text.to_string(), result["isError"].clone())
    };
    let (text, is_error) = call("over.html");
    assert_eq!(is_error, true, "{text}");
    assert!(
        text.starts_with("worker_memory_limit: ") && text.contains("limit of 7 MB"),
        "{text}"
    );
    // #14378: HTML past the depth limit is a tool error that names it.
    let (text, is_error) = call("deep.html");
    assert_eq!(is_error, true, "{text}");
    assert!(
        text.starts_with("depth_limit: ") && text.contains("1024 levels"),
        "{text}"
    );
    let (text, is_error) = call("next.html");
    assert_eq!(is_error, false, "{text}");
    assert!(text.ends_with(" 7"), "{text}");
    drop(stdin);
    assert!(child.wait().unwrap().success());
}
