//! End-to-end smoke: the real binaries only, every path in a temp directory.
//!
//! `trusty-browser --state <tmp> serve` (with the `test-seams` env switch:
//! in-memory key store, open enrollment check), `native-host` driven by a
//! fake Chrome on its stdio for pairing, connect and the worker, then
//! `trusty-browser-mcp` in connect mode for `tools/list`, `browser_connect`,
//! `browser_select`, one `page_read` and one `page_replace_text` (#14053), then `browser_tabs`, `page_screenshot`,
//! `browser_open_tab` and `browser_close_tab` (#11208, #11211 AC5), and a clean
//! shutdown that leaves no child process and no socket behind. A second case
//! runs workflow mode (`--credential`): claim, snapshot, click, release (#11207).
//!
//! macOS only: pairing runs through popup enrollment, whose native-host side
//! (`peer_darwin::verify_enrollment_service`, Darwin `LOCAL_PEERPID`/libproc)
//! exists only on macOS; elsewhere it refuses every peer by design.
#![cfg(target_os = "macos")]

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use trusty_browser::peer_darwin::ORIGIN;
use trusty_browser::proof::{Hello, Role, pairing_proof};

const BROWSER: &str = env!("CARGO_BIN_EXE_trusty-browser");
const MCP: &str = env!("CARGO_BIN_EXE_trusty-browser-mcp");
const PROFILE: &str = "0dcdaf05-6de3-4872-9ad0-186105244c23";
const EMAIL: &str = "alpha@example.test";
const KEY: &str = "bc1755f18c664ce836300569acb31692fca2cbfa21aeb25edf99aa8127951418";
const NONCE: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
const WAIT: Duration = Duration::from_secs(20);

/// Every child the test starts; killed on drop so a failed assert leaks nothing.
#[derive(Default)]
struct Children(Vec<Child>);

impl Drop for Children {
    fn drop(&mut self) {
        for c in &mut self.0 {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

fn wait_exit(child: &mut Child, what: &str) -> std::process::ExitStatus {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            return status;
        }
        assert!(
            start.elapsed() < WAIT,
            "{what} did not exit within {WAIT:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn env_for(cmd: &mut Command, home: &Path) {
    // HOME points into the temp tree so no default path reaches ~/.trusty.
    cmd.env_clear()
        .env("HOME", home)
        .env("PATH", "/usr/bin:/bin")
        .stderr(Stdio::inherit());
}

fn write_frame(w: &mut impl Write, body: &Value) {
    let bytes = serde_json::to_vec(body).expect("json");
    w.write_all(&(bytes.len() as u32).to_ne_bytes())
        .expect("head");
    w.write_all(&bytes).expect("body");
    w.flush().expect("flush");
}

/// A reader thread turning native-message frames into parsed values.
fn frames(mut r: impl Read + Send + 'static) -> Receiver<Value> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        loop {
            let mut head = [0u8; 4];
            if r.read_exact(&mut head).is_err() {
                return;
            }
            let mut body = vec![0u8; u32::from_ne_bytes(head) as usize];
            if r.read_exact(&mut body).is_err() {
                return;
            }
            let v = serde_json::from_slice(&body).expect("frame json");
            if tx.send(v).is_err() {
                return;
            }
        }
    });
    rx
}

/// A `native-host` child, as Chrome launches it, for `socket`.
fn host(state: &Path, home: &Path, socket: &str) -> (Child, ChildStdin, Receiver<Value>) {
    let mut cmd = Command::new(BROWSER);
    cmd.arg("native-host")
        .arg("--socket")
        .arg(state.join(socket))
        .arg(ORIGIN)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    env_for(&mut cmd, home);
    let mut child = cmd.spawn().expect("spawn native-host");
    let stdin = child.stdin.take().expect("stdin");
    let rx = frames(child.stdout.take().expect("stdout"));
    (child, stdin, rx)
}

/// One popup op through a fresh native host on `enrollment.sock`.
fn popup(state: &Path, home: &Path, op: &str) -> Value {
    let (mut child, mut stdin, rx) = host(state, home, "enrollment.sock");
    write_frame(
        &mut stdin,
        &json!({"op": op, "profile": PROFILE, "email": EMAIL, "key": KEY}),
    );
    let reply = rx.recv_timeout(WAIT).expect("popup reply");
    drop(stdin);
    let status = wait_exit(&mut child, "enrollment native-host");
    assert!(status.success(), "enrollment native-host exited {status}");
    reply
}

/// Page data of a console read: page text, a secret and an address. None may reach a process's stderr (#11213 F4).
const PAGE: [&str; 3] = ["CANARY-PAGE-TEXT", "CANARY-hunter2", "canary-host.example"];

/// What the worker answers to the `n`th console read: a good result, then each way to fail.
fn console_answer(n: usize, cmd: &Value) -> Value {
    let text = format!("{} token={} https://{}/x", PAGE[0], PAGE[1], PAGE[2]);
    let place = json!({"url": format!("https://{}/app.js", PAGE[2]), "line": 1, "column": 1});
    let good = json!({"document": "doc-1", "reloaded": false, "stopped": "window", "frames_attached": false,
        "workers_attached": false, "texts_cut": 0, "frame_origins": [],
        "counts": {"script_errors": 1, "console": 1, "failed_requests": 1},
        "not_read": {"frames": 0, "workers": 0, "contexts": 0},
        "script_errors": [{"level": "error", "text": text, "source": place, "stack": [place], "before_call": false}],
        "console": [{"level": "log", "text": text, "source": null, "stack": [], "before_call": false}],
        "failed_requests": [{"method": "GET", "url": place["url"], "status": 500, "error": null}]});
    let mut odd = good.clone();
    odd["headers"] = json!(text);
    let mut wrong = good.clone();
    wrong["console"][0]["level"] = json!(text);
    let failed = |error: &str| {
        json!({"id": cmd["id"], "ok": false, "error": error, "tab": 7, "reason": text,
            "cause": text, "next": text, "site": text, "exception": text})
    };
    let ok = |result: Value| json!({"id": cmd["id"], "ok": true, "email": cmd["email"], "result": result, "tab": cmd["tab"]});
    match n {
        0 => ok(good),
        1 => ok(odd),
        2 => ok(wrong),
        3 => failed("DebuggerBusy"),
        4 => failed("BrowserTooOld"),
        5 => failed(&text),
        _ => json!({"id": cmd["id"], "ok": false, "error": "BrowserDisconnected",
            "reason": "debugger_detached", "site": "console.detach", "exception": text}),
    }
}
const CONSOLE_READS: usize = 7;
const OP_CONSOLE: &str = "page_console_read";

/// The fake extension worker: answers every broker command until the host closes.
fn fake_worker(mut stdin: ChildStdin, rx: Receiver<Value>) -> JoinHandle<Vec<String>> {
    std::thread::spawn(move || {
        let mut ops: Vec<String> = Vec::new();
        while let Ok(cmd) = rx.recv() {
            let op = cmd["op"].as_str().unwrap_or_default().to_owned();
            if op == "page_console_read" {
                let n = ops.iter().filter(|o| **o == op).count();
                write_frame(&mut stdin, &console_answer(n, &cmd));
                ops.push(op);
                continue;
            }
            let result = match op.as_str() {
                "page_tab" => json!({"access": true, "document": "doc-1",
                    "origin": "https://example.test", "title": "Example"}),
                "page_read" => json!({"document": "doc-1", "origin": "https://example.test",
                    "url": "https://example.test/a", "title": "Example", "text": "",
                    "elements": [{"ref": "e1", "role": "button", "name": "Go"}],
                    "truncated": false}),
                // #11208, #11211: the tab and capture verbs.
                "page_tabs" => json!({"tabs": [{"tab": 7, "window": 1, "index": 0,
                    "active": true, "access": true, "origin": "https://example.test",
                    "title": "Example"}]}),
                "page_screenshot" => json!({"document": "doc-1", "data": png_800x600(),
                    "region": {"x": 0, "y": 0, "width": 800, "height": 600},
                    "metrics": {"css_width": 800, "css_height": 600,
                        "device_pixel_ratio": 1, "zoom": 1, "scroll_x": 0, "scroll_y": 0}}),
                "page_open_tab" => json!({"tab": 12, "window": 1, "access": true,
                    "document": "doc-2", "origin": "https://example.test", "title": "New"}),
                "page_close_tab" => json!({"closed": true}),
                // #14053
                "page_replace_text" => json!({"document": "doc-1", "matches": 1,
                    "before": "<p>old</p>", "after": "<p>new</p>"}),
                _ => json!({"document": "doc-1"}),
            };
            let reply = json!({"id": cmd["id"], "ok": true, "email": cmd["email"],
                "result": result, "tab": cmd["tab"]});
            write_frame(&mut stdin, &reply);
            ops.push(op);
        }
        ops
    })
}

/// A base64 PNG header whose IHDR names an 800x600 image.
fn png_800x600() -> String {
    use base64::Engine as _;
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    png.extend(800u32.to_be_bytes());
    png.extend(600u32.to_be_bytes());
    base64::engine::general_purpose::STANDARD.encode(&png)
}

struct Mcp {
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<String>,
    next: u64,
}

impl Mcp {
    fn send(&mut self, msg: &Value) {
        let mut line = serde_json::to_vec(msg).expect("json");
        line.push(b'\n');
        self.stdin.write_all(&line).expect("mcp write");
        self.stdin.flush().expect("mcp flush");
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let id = self.next;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let line = self.lines.recv_timeout(WAIT).expect("mcp reply");
        let v: Value = serde_json::from_str(&line).expect("mcp json");
        assert_eq!(v["id"], json!(id), "{v}");
        v
    }

    /// A tool's text payload; panics when the tool reports an error.
    fn tool(&mut self, name: &str, args: Value) -> String {
        let v = self.call("tools/call", json!({"name": name, "arguments": args}));
        let result = &v["result"];
        assert_ne!(result["isError"], json!(true), "{name}: {v}");
        result["content"][0]["text"]
            .as_str()
            .expect("text")
            .to_owned()
    }
}

fn private_tree() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let root = tempfile::tempdir().expect("tempdir");
    let canon = fs::canonicalize(root.path()).expect("canon");
    let state = canon.join("state");
    let home = canon.join("home");
    for d in [&state, &home] {
        fs::create_dir(d).expect("mkdir");
        fs::set_permissions(d, fs::Permissions::from_mode(0o700)).expect("chmod");
    }
    (root, state, home)
}

/// A file in `root` for a child's stderr, and its path.
fn stderr_file(root: &Path, name: &str) -> (Stdio, PathBuf) {
    let path = root.join(name);
    (fs::File::create(&path).expect("stderr file").into(), path)
}

fn sockets(state: &Path) -> Vec<String> {
    use std::os::unix::fs::FileTypeExt;
    fs::read_dir(state)
        .expect("read state")
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_socket()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect()
}

/// Steps 1 to 4: `serve`, pairing, the worker's native port and Connect.
/// Returns the fake worker's thread; `kids` holds `serve` then the worker host.
/// `serve_err` takes the broker's stderr.
fn serve_paired_connected(
    state: &Path,
    home: &Path,
    kids: &mut Children,
    serve_err: Stdio,
) -> JoinHandle<Vec<String>> {
    // 1. serve, argv exactly as launchd runs it so the host's broker pin passes.
    let mut cmd = Command::new(BROWSER);
    cmd.arg("--state")
        .arg(state)
        .arg("serve")
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    env_for(&mut cmd, home);
    cmd.env("TRUSTY_BROWSER_TEST_SEAMS", "1").stderr(serve_err);
    kids.0.push(cmd.spawn().expect("spawn serve"));
    let start = Instant::now();
    while sockets(state).len() < 4 {
        assert!(
            start.elapsed() < WAIT,
            "broker sockets: {:?}",
            sockets(state)
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    // 2. pairing through the native host, as the popup does it.
    let paired = popup(state, home, "pair");
    assert_eq!(paired, json!({"ok": true, "profile": PROFILE}));

    // 3. the worker's native port: hello, challenge, proof, ack.
    let (worker_child, mut worker_in, worker_rx) = host(state, home, "service.sock");
    kids.0.push(worker_child);
    write_frame(
        &mut worker_in,
        &json!({"type": "hello", "profile": PROFILE, "email": EMAIL,
            "incarnation": "inc-1", "nonce": NONCE}),
    );
    let challenge = worker_rx.recv_timeout(WAIT).expect("challenge");
    let server = challenge["nonce"].as_str().expect("nonce").to_owned();
    let fields = Hello {
        profile: PROFILE,
        email: EMAIL,
        incarnation: "inc-1",
        nonce: NONCE,
    };
    let proof = pairing_proof(KEY, Role::Extension, &fields, &server).expect("proof");
    write_frame(&mut worker_in, &json!({"type": "proof", "proof": proof}));
    let ack = worker_rx.recv_timeout(WAIT).expect("ack");
    assert_eq!(ack["ok"], json!(true), "{ack}");
    let worker = fake_worker(worker_in, worker_rx);

    // 4. the popup's connect grants this profile to agents.
    let connected = popup(state, home, "connect");
    assert_eq!(connected["ok"], json!(true), "{connected}");
    worker
}

/// Step 5: `trusty-browser-mcp` with `args` and its stderr to `mcp_err`,
/// initialized; returns it and its tool names.
fn mcp_server(state: &Path, home: &Path, args: &[&Path], mcp_err: Stdio) -> (Mcp, Vec<String>) {
    let mut cmd = Command::new(MCP);
    cmd.arg("--state")
        .arg(state)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    env_for(&mut cmd, home);
    cmd.stderr(mcp_err);
    let mut child = cmd.spawn().expect("spawn mcp");
    let stdin = child.stdin.take().expect("stdin");
    let stdout = child.stdout.take().expect("stdout");
    let (tx, lines) = channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { return };
            if tx.send(line).is_err() {
                return;
            }
        }
    });
    let mut mcp = Mcp {
        child,
        stdin,
        lines,
        next: 0,
    };
    let init = mcp.call(
        "initialize",
        json!({"protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "smoke", "version": "0"}}),
    );
    assert_eq!(
        init["result"]["serverInfo"]["name"],
        json!("trusty-browser")
    );
    mcp.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let tools = mcp.call("tools/list", json!({}));
    let names = tools["result"]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .filter_map(|t| t["name"].as_str().map(str::to_owned))
        .collect();
    (mcp, names)
}

/// Step 6: clean shutdown (MCP on EOF, broker on SIGTERM, worker host on broker
/// loss) leaving no child and no socket; returns the ops the worker answered.
fn shut_down(
    mcp: Mcp,
    mut kids: Children,
    worker: JoinHandle<Vec<String>>,
    state: &Path,
) -> Vec<String> {
    let Mcp {
        mut child, stdin, ..
    } = mcp;
    drop(stdin);
    let status = wait_exit(&mut child, "trusty-browser-mcp");
    assert!(status.success(), "trusty-browser-mcp exited {status}");

    let serve_pid = kids.0[0].id() as libc::pid_t;
    // SAFETY: kill on our own live child's pid.
    assert_eq!(unsafe { libc::kill(serve_pid, libc::SIGTERM) }, 0);
    let status = wait_exit(&mut kids.0[0], "serve");
    assert!(status.success(), "serve exited {status}");
    let status = wait_exit(&mut kids.0[1], "worker native-host");
    assert!(status.success(), "worker native-host exited {status}");
    let ops = worker.join().expect("worker thread");

    assert_eq!(sockets(state), Vec::<String>::new(), "leaked sockets");
    for c in &mut kids.0 {
        assert!(c.try_wait().expect("try_wait").is_some(), "leaked child");
    }
    ops
}

#[test]
fn smoke_serve_pair_connect_page_op_shutdown() {
    let (root, state, home) = private_tree();
    let (serve_err, serve_log) = stderr_file(root.path(), "serve.err");
    let (mcp_err, mcp_log) = stderr_file(root.path(), "mcp.err");
    let mut kids = Children::default();
    let worker = serve_paired_connected(&state, &home, &mut kids, serve_err);

    // 5. trusty-browser-mcp in connect mode.
    let (mut mcp, names) = mcp_server(&state, &home, &[], mcp_err);
    assert!(
        names.iter().any(|n| n == "browser_connect") && names.iter().any(|n| n == "page_read"),
        "{names:?}"
    );

    let attached = mcp.tool("browser_connect", json!({}));
    assert!(attached.contains(PROFILE), "{attached}");
    let selected = mcp.tool("browser_select", json!({"tab": 7}));
    assert!(selected.contains("doc-1"), "{selected}");
    let lease: Value = serde_json::from_str(&selected).expect("select json");
    let read = mcp.tool("page_read", json!({"lease": lease["lease"]}));
    assert!(read.contains("https://example.test/a"), "{read}");

    // #14053: the range replacement through the binaries.
    let replaced = mcp.tool(
        "page_replace_text",
        json!({"lease": lease["lease"], "ref": "e1", "find": "old", "replace": "new"}),
    );
    let replaced: Value = serde_json::from_str(&replaced).expect("replace json");
    assert_eq!(replaced["after"], json!("<p>new</p>"), "{replaced}");

    // #11208 AC5, #11211 AC5: the tab tools and the screenshot through the binaries.
    let tabs: Value = serde_json::from_str(&mcp.tool("browser_tabs", json!({}))).expect("tabs");
    assert_eq!(tabs["tabs"][0]["tab"], json!(7), "{tabs}");
    let shot = mcp.call(
        "tools/call",
        json!({"name": "page_screenshot", "arguments": {"lease": lease["lease"]}}),
    );
    let content = &shot["result"]["content"];
    assert_eq!(content[1]["type"], json!("image"), "{shot}");
    assert_eq!(content[1]["mimeType"], json!("image/png"), "{shot}");
    let meta: Value =
        serde_json::from_str(content[0]["text"].as_str().expect("text")).expect("screenshot json");
    assert_eq!(
        (meta["width"].clone(), meta["height"].clone()),
        (json!(800), json!(600))
    );
    assert!(meta["capture_id"].is_string(), "{meta}");
    let opened = mcp.tool(
        "browser_open_tab",
        json!({"url": "https://example.test/new", "request_id": "o1"}),
    );
    let opened: Value = serde_json::from_str(&opened).expect("open json");
    assert_eq!(opened["tab"], json!(12), "{opened}");
    assert!(opened["lease"].is_string(), "{opened}");
    let closed = mcp.tool("browser_close_tab", json!({"tab": 12, "request_id": "c1"}));
    let closed: Value = serde_json::from_str(&closed).expect("close json");
    assert_eq!(closed["closed"], json!(true), "{closed}");

    // #11213 F4: console reads that work and that fail in each way.
    let mut lease = json!({"lease": lease["lease"]});
    let console = mcp.tool("browser_console_read", lease.clone());
    assert!(
        console.contains(PAGE[0]) && !console.contains(PAGE[1]),
        "{console}"
    );
    for n in 1..CONSOLE_READS {
        if n == CONSOLE_READS - 1 {
            // The unknown error ended the lease.
            let again = mcp.tool("browser_select", json!({"tab": 7}));
            let again: Value = serde_json::from_str(&again).expect("select json");
            lease = json!({"lease": again["lease"]});
        }
        let args = json!({"name": "browser_console_read", "arguments": lease});
        let got = mcp.call("tools/call", args).to_string();
        assert!(
            got.contains(r#"\"ok\":false"#) || got.contains(r#""isError":true"#),
            "{n}: {got}"
        );
    }

    // 6. clean shutdown.
    let mut ops = shut_down(mcp, kids, worker, &state);
    // #12983: the two selects (#11213 adds the second) and the open name the tab; the clear at the session's end races
    // the broker's own end.
    let marks = ops.iter().filter(|op| *op == "tab_mark").count();
    assert!((3..=4).contains(&marks), "{ops:?}");
    ops.retain(|op| op != "tab_mark");
    assert_eq!(
        ops,
        [
            "page_tab",
            "page_read",
            "page_replace_text",
            "page_tabs",
            "page_screenshot",
            "page_open_tab",
            "page_close_tab"
        ]
        .into_iter()
        .chain([OP_CONSOLE; CONSOLE_READS - 1])
        .chain(["page_tab", OP_CONSOLE])
        .collect::<Vec<_>>()
    );
    let logged = fs::read_to_string(&serve_log).expect("serve stderr");
    assert!(
        logged.contains("TEST SEAMS"),
        "the broker's stderr was not captured: {logged:?}"
    );
    let audit = fs::read_to_string(state.join("audit.jsonl")).expect("audit");
    // One line when a read is let in and one for its outcome.
    let lines = audit.matches(OP_CONSOLE).count();
    assert_eq!(lines, 2 * CONSOLE_READS, "{audit}");
    for text in [
        &logged,
        &fs::read_to_string(&mcp_log).expect("mcp stderr"),
        &audit,
    ] {
        for page in PAGE {
            assert!(!text.contains(page), "{page}: {text}");
        }
    }
}

/// #11207: workflow mode through the binaries: `open` with a credential file
/// attaches to the Connect grant, then claim, snapshot, click and release.
#[test]
fn smoke_workflow_open_claim_snapshot_click_release() {
    let (root, state, home) = private_tree();
    let (serve_err, _) = stderr_file(root.path(), "serve.err");
    let (mcp_err, _) = stderr_file(root.path(), "mcp.err");
    let mut kids = Children::default();
    let worker = serve_paired_connected(&state, &home, &mut kids, serve_err);

    let cred = home.join("smoke.json");
    fs::write(&cred, br#"{"workflow": "smoke", "ticket": "smoke-ticket"}"#).expect("cred");
    fs::set_permissions(&cred, fs::Permissions::from_mode(0o600)).expect("chmod");
    let args = [Path::new("--credential"), cred.as_path()];
    let (mut mcp, names) = mcp_server(&state, &home, &args, mcp_err);
    assert_eq!(
        names,
        [
            "browser_claim",
            "browser_snapshot",
            "browser_click",
            "browser_release"
        ]
    );

    let claimed: Value =
        serde_json::from_str(&mcp.tool("browser_claim", json!({}))).expect("claim json");
    assert_eq!(claimed["tab"], json!(7), "{claimed}");
    let lease = claimed["lease"].clone();
    assert!(lease.is_string(), "{claimed}");
    let snapshot = mcp.tool("browser_snapshot", json!({"lease": lease}));
    assert!(snapshot.contains("https://example.test/a"), "{snapshot}");
    let clicked: Value =
        serde_json::from_str(&mcp.tool("browser_click", json!({"lease": lease, "marker": "e1"})))
            .expect("click json");
    assert_eq!(clicked["document"], json!("doc-1"), "{clicked}");
    let released: Value =
        serde_json::from_str(&mcp.tool("browser_release", json!({"lease": lease})))
            .expect("release json");
    assert_eq!(released, json!({"ok": true}));

    let ops = shut_down(mcp, kids, worker, &state);
    assert_eq!(ops, ["page_tabs", "page_tab", "page_read", "page_click"]);
}
