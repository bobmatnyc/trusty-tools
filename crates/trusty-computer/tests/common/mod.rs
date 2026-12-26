//! Fake cua-driver daemon and fixture state for tests (port of the spike's
//! `tests/fake_driver.py` and `fixture/fixture_app.py`).
//!
//! Why: no test may reach the real cua-driver or Bob's desktop (issue #11460);
//! every broker, supervisor and redaction test talks to this fake instead.
//! What: [`FixtureState`] holds a field's text and a button's press count and
//! writes them atomically to a JSON readback file. [`FakeDaemon`] serves the
//! daemon's NDJSON wire format (`metadata`, `call`) on a Unix socket under a
//! temp dir, records every call, and drives the fixture on `click` and
//! `type_text` / `set_value`. [`window_state`] is the snapshot it answers.
//! Test: `fake_daemon_speaks_ndjson_and_drives_fixture` in `tests/spike_fixture.rs`.
#![allow(dead_code)] // Each test target uses a different part of the harness.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;

use serde_json::{Value, json};

pub mod dialog;
pub mod live;
pub mod pty;
pub mod rig;

/// A pid (or window id) the fake answers with a bounded `isError` refusal, as the real daemon does.
pub const OUT_OF_MANIFEST_PID: u64 = 99;

/// The fixture app's observable state.
#[derive(Debug, Clone)]
pub struct FixtureState {
    pub readback: PathBuf,
    pub title: String,
    pub text: String,
    pub clicks: u64,
    pub keystrokes: u64,
}

impl FixtureState {
    pub fn new(readback: &Path) -> FixtureState {
        FixtureState {
            readback: readback.to_owned(),
            title: "trusty-computer fixture".to_owned(),
            text: String::new(),
            clicks: 0,
            keystrokes: 0,
        }
    }

    pub fn set_text(&mut self, text: &str) {
        let grown = text
            .chars()
            .count()
            .saturating_sub(self.text.chars().count());
        self.keystrokes += grown as u64;
        self.text = text.to_owned();
        self.flush();
    }

    pub fn press(&mut self) {
        self.clicks += 1;
        self.flush();
    }

    /// Write the readback atomically (temp file, then rename).
    pub fn flush(&self) {
        let data = json!({
            "title": self.title, "text": self.text, "clicks": self.clicks,
            "keystrokes": self.keystrokes, "pid": std::process::id(),
        });
        let tmp = self.readback.with_extension("tmp");
        fs::write(&tmp, data.to_string()).expect("write fixture readback");
        fs::rename(&tmp, &self.readback).expect("rename fixture readback");
    }
}

/// The readback file as JSON.
pub fn read_state(readback: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(readback).expect("read readback")).expect("json")
}

/// A window with a field, a counting button, an inert button and a menu bar.
pub fn window_state(clicks: u64) -> Value {
    let tree = [
        "- [0] AXWindow \"fixture\" [actions=[raise]]".to_owned(),
        "  - [1] AXTextField = \"\" [actions=[confirm]]".to_owned(),
        format!("  - AXStaticText = \"clicks={clicks}\""),
        "  - [2] AXButton \"Press Me\" [actions=[press]]".to_owned(),
        "  - [3] AXButton \"Inert\" [actions=[press]]".to_owned(),
        "- [4] AXMenuBar [actions=[cancel]]".to_owned(),
        "  - [5] AXMenuBarItem \"Apple\" [actions=[press]]".to_owned(),
        "    - [6] AXMenuItem \"Recent Items\" [actions=[press]]".to_owned(),
        "    - [7] AXMenuItem \"Shut Down\" [actions=[press]]".to_owned(),
    ]
    .join("\n");
    // (element_index, role, label, parent_index, element_token)
    type Row = (
        i64,
        &'static str,
        Option<&'static str>,
        Option<i64>,
        &'static str,
    );
    let rows: [Row; 8] = [
        (0, "AXWindow", Some("fixture"), None, "tok-window"),
        (1, "AXTextField", Some(""), Some(0), "tok-field"),
        (2, "AXButton", Some("Press Me"), Some(0), "tok-button"),
        (3, "AXButton", Some("Inert"), Some(0), "tok-inert"),
        (4, "AXMenuBar", None, None, "tok-menubar"),
        (5, "AXMenuBarItem", Some("Apple"), Some(4), "tok-apple"),
        (6, "AXMenuItem", Some("Recent Items"), Some(5), "tok-recent"),
        (7, "AXMenuItem", Some("Shut Down"), Some(5), "tok-shut"),
    ];
    let elements: Vec<Value> = rows
        .iter()
        .map(|(i, r, l, p, t)| {
            json!({"element_index": i, "role": r, "label": l, "parent_index": p, "element_token": t})
        })
        .collect();
    json!({
        "content": [{"type": "text", "text": format!("Window state\n{tree}")}],
        "structuredContent": {
            "elements": elements, "tree_markdown": tree,
            "element_count": elements.len(), "returned_element_count": elements.len(),
        },
    })
}

/// The base64 image the fake daemon attaches (a 1x1 PNG).
pub const FAKE_PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

/// `snap` as cua-driver 0.23.2 answers `args`: window fields, and an image
/// part unless `include_screenshot` is false (the driver default is true,
/// #11694), or always when `force` (a driver that ignores the flag).
pub fn with_capture(mut snap: Value, args: &Value, force: bool) -> Value {
    let sc = &mut snap["structuredContent"];
    sc["pid"] = args["pid"].clone();
    sc["window_id"] = args["window_id"].clone();
    // #11694: 0.23.2 says `false` even on a full walk; the counts carry it.
    sc["elements_complete"] = json!(false);
    sc["total_element_count"] = sc["returned_element_count"].clone();
    if force || args.get("include_screenshot") != Some(&json!(false)) {
        sc["screenshot_frame_valid"] = json!(true);
        sc["screenshot_width"] = json!(1);
        sc["screenshot_height"] = json!(1);
        let image = json!({"type": "image", "data": FAKE_PNG, "mimeType": "image/png"});
        if let Some(parts) = snap["content"].as_array_mut() {
            parts.push(image);
        }
    }
    snap
}

#[derive(Debug, Default)]
struct Shared {
    calls: Vec<(String, Value)>,
    fixture: Option<FixtureState>,
    ended: Vec<String>,
    /// Every call gets the manifest idle-timeout lockout (until a new daemon).
    idle_locked: bool,
    /// `get_window_state` is refused.
    readback_broken: bool,
    /// `structuredContent.effect` of every non-snapshot result.
    effect: Option<String>,
    /// `get_window_state` answers text only (`"text_only"`), an `isError`
    /// result carrying the whole tree and an image (`"refused"`), attaches
    /// an image even when asked for none, to every reply (`"image_always"`),
    /// or answers a tree with a password field (`"secure"`) or a degraded
    /// tree (`"degraded"`).
    snapshot_mode: Option<&'static str>,
    /// #11696: `screenshot_width` and `screenshot_height` of every later capture.
    frame: Option<(f64, f64)>,
    /// #11696 Phase B: `structuredContent.windows` of every later `list_windows`.
    windows: Option<Value>,
    /// #13164: a `zoom` switches every later snapshot to `"secure"`.
    secure_after_zoom: bool,
    /// #13164: every `zoom` answers `ok: false` with a JPEG part.
    zoom_refused: bool,
    /// #13164: a `zoom` breaks every later `get_window_state`.
    readback_broken_after_zoom: bool,
    /// #13167: `structuredContent` of every later `verify_state`.
    verify: Option<Value>,
    /// #14056: the value of a focused text area every snapshot shows; `None`
    /// is no text area, so neither an AX insert nor a paste lands.
    text_area: Option<String>,
    /// #14056: what a `press_key` `cmd+v` inserts into the text area.
    paste_inserts: Option<String>,
    /// #14056: a call to this tool finds its session ended.
    end_session_at: Option<String>,
}

/// A fake daemon serving NDJSON on a Unix socket.
pub struct FakeDaemon {
    pub socket_path: PathBuf,
    pub version: String,
    shared: Arc<Mutex<Shared>>,
}

impl FakeDaemon {
    /// Bind `socket_path` and serve each connection on its own thread.
    pub fn start(socket_path: &Path, version: &str, fixture: Option<FixtureState>) -> FakeDaemon {
        let listener = UnixListener::bind(socket_path).expect("bind fake daemon socket");
        let shared = Arc::new(Mutex::new(Shared {
            calls: Vec::new(),
            fixture,
            ended: Vec::new(),
            idle_locked: false,
            readback_broken: false,
            effect: None,
            snapshot_mode: None,
            frame: None,
            windows: None,
            secure_after_zoom: false,
            zoom_refused: false,
            readback_broken_after_zoom: false,
            verify: None,
            text_area: None,
            paste_inserts: None,
            end_session_at: None,
        }));
        let (state, version_owned) = (Arc::clone(&shared), version.to_owned());
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (state, version) = (Arc::clone(&state), version_owned.clone());
                thread::spawn(move || serve(stream, &state, &version));
            }
        });
        FakeDaemon {
            socket_path: socket_path.to_owned(),
            version: version.to_owned(),
            shared,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().expect("fake daemon lock")
    }

    /// Every `call` received, in order.
    pub fn calls(&self) -> Vec<(String, Value)> {
        self.lock().calls.clone()
    }

    /// End `session`: later calls naming it get the daemon's session-ended refusal.
    pub fn end_session(&self, session: &str) {
        self.lock().ended.push(session.to_owned());
    }

    /// Lock the daemon out as an elapsed manifest `idle_timeout` does.
    pub fn lock_out(&self) {
        self.lock().idle_locked = true;
    }

    /// Refuse every later `get_window_state`.
    pub fn break_readback(&self) {
        self.lock().readback_broken = true;
    }

    /// Answer every later non-snapshot call with `structuredContent.effect`.
    pub fn set_effect(&self, effect: &str) {
        self.lock().effect = Some(effect.to_owned());
    }

    /// Answer every later `get_window_state` as [`Shared::snapshot_mode`] says.
    pub fn set_snapshot_mode(&self, mode: &'static str) {
        self.lock().snapshot_mode = Some(mode);
    }

    /// Report a `width` x `height` window in every later capture (#11696).
    pub fn set_frame(&self, width: f64, height: f64) {
        self.lock().frame = Some((width, height));
    }

    /// Answer every later `list_windows` with `windows` (#11696 Phase B).
    pub fn set_windows(&self, windows: Value) {
        self.lock().windows = Some(windows);
    }

    /// Show a password field in every snapshot after the next `zoom` (#13164).
    pub fn secure_after_zoom(&self) {
        self.lock().secure_after_zoom = true;
    }

    /// Answer every later `zoom` with `ok: false` that still carries pixels (#13164).
    pub fn refuse_zoom(&self) {
        self.lock().zoom_refused = true;
    }

    /// Refuse every `get_window_state` after the next `zoom` (#13164).
    pub fn break_readback_after_zoom(&self) {
        self.lock().readback_broken_after_zoom = true;
    }

    /// Answer every later `verify_state` with `structured` (#13167).
    pub fn set_verify(&self, structured: Value) {
        self.lock().verify = Some(structured);
    }

    /// Show a focused text area holding `value`; a `cmd+v` inserts `pasted` (#14056).
    pub fn text_area(&self, value: &str, pasted: Option<&str>) {
        let mut state = self.lock();
        state.text_area = Some(value.to_owned());
        state.paste_inserts = pasted.map(str::to_owned);
    }

    /// The focused text area's value, if there is one (#14056).
    pub fn text_area_value(&self) -> Option<String> {
        self.lock().text_area.clone()
    }

    /// End the session when a call to `tool` arrives (#14056).
    pub fn end_session_at(&self, tool: &str) {
        self.lock().end_session_at = Some(tool.to_owned());
    }

    /// The fixture's current state.
    pub fn fixture(&self) -> Option<FixtureState> {
        self.lock().fixture.clone()
    }
}

impl Drop for FakeDaemon {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.socket_path);
    }
}

fn serve(stream: UnixStream, shared: &Mutex<Shared>, version: &str) {
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    for line in BufReader::new(stream).lines() {
        let Ok(line) = line else { return };
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(req) => answer(&req, shared, version),
            Err(e) => json!({"ok": false, "error": format!("bad json: {e}"), "exit_code": 64}),
        };
        if writeln!(writer, "{reply}").is_err() {
            return;
        }
    }
}

fn answer(req: &Value, shared: &Mutex<Shared>, version: &str) -> Value {
    let method = req
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if method == "metadata" {
        return json!({"ok": true, "result": {"driver_version": version, "pid": 4242, "embedded": false}});
    }
    if method != "call" {
        return json!({"ok": false, "error": format!("unknown method {method}"), "exit_code": 64});
    }
    let name = req.get("name").and_then(Value::as_str).unwrap_or_default();
    let args = req.get("args").cloned().unwrap_or_else(|| json!({}));
    let mut state = shared.lock().expect("fake daemon lock");
    state.calls.push((name.to_owned(), args.clone()));
    if state.idle_locked {
        return json!({"ok": false, "error": "Policy loading error: capability manifest idle timeout exceeded", "exit_code": 1});
    }
    let session = args
        .get("session")
        .and_then(Value::as_str)
        .map(str::to_owned);
    if let Some(session) = session {
        if state.end_session_at.as_deref() == Some(name) {
            state.ended.push(session.clone());
        }
        if name == "start_session" {
            state.ended.retain(|s| *s != session);
        } else if state.ended.contains(&session) {
            // Exact cua-driver 0.23.2 text (tests/fixtures/evidence/session-ended-0.23.2.txt).
            let error = format!(
                "session '{session}' has ended; tool call '{name}' was rejected. Call start_session \
                 with this id to revive it before issuing further actions, or use a new session id."
            );
            return json!({"ok": false, "error": error, "exit_code": 1});
        }
    }
    if args.get("pid") == Some(&json!(OUT_OF_MANIFEST_PID))
        || args.get("window_id") == Some(&json!(OUT_OF_MANIFEST_PID))
    {
        let message = "protected resource is outside the capability manifest: desktop application pid 99 is outside the capability manifest";
        return json!({"ok": true, "result": {"content": [{"type": "text", "text": message}], "isError": true,
            "structuredContent": {"refusal": {"code": "bounded_resource_outside_manifest", "message": message}, "status": "refused"}}});
    }
    if name == "get_window_state" && state.readback_broken {
        return json!({"ok": false, "error": "snapshot failed", "exit_code": 1});
    }
    let force_image = matches!(state.snapshot_mode, Some("refused" | "image_always"));
    if name == "get_window_state" && matches!(state.snapshot_mode, Some("text_only" | "refused")) {
        let mut snap = with_capture(window_state(0), &args, force_image);
        let obj = snap.as_object_mut().expect("object");
        obj.remove("structuredContent");
        if state.snapshot_mode == Some("refused") {
            obj.insert("isError".into(), json!(true));
        }
        return json!({"ok": true, "result": snap});
    }
    if name == "get_window_state" {
        let clicks = state.fixture.as_ref().map_or(0, |f| f.clicks);
        let mut snap = with_capture(window_state(clicks), &args, force_image);
        let sc = &mut snap["structuredContent"];
        if let (Some((w, h)), Some(_)) = (state.frame, sc.get("screenshot_width")) {
            sc["screenshot_width"] = json!(w);
            sc["screenshot_height"] = json!(h);
        }
        match state.snapshot_mode {
            Some("secure") => {
                // #11694: the 0.23.2 shape — no subrole, a localized description.
                let field = json!({"element_index": 8, "role": "AXTextField", "value": "",
                    "value_description": "contains secure text", "parent_index": 0,
                    "element_token": "tok-pw"});
                let elements = sc["elements"].as_array_mut().expect("elements");
                elements.push(field);
                // #11694: a full walk counts the field it returns.
                let n = json!(elements.len());
                sc["returned_element_count"] = n.clone();
                sc["total_element_count"] = n;
            }
            Some("degraded") => sc["degraded"] = json!(true),
            Some("menus") => {
                // #11695: an app menu holding German "Dienste" (Services), then File > New.
                let rows = [
                    (9, "AXMenuBarItem", "Fixture", 4),
                    (10, "AXMenuItem", "Dienste", 9),
                    (11, "AXMenuBarItem", "File", 4),
                    (12, "AXMenuItem", "New", 11),
                ];
                let elements = sc["elements"].as_array_mut().expect("elements");
                for (i, role, label, parent) in rows {
                    elements.push(json!({"element_index": i, "role": role, "label": label,
                        "parent_index": parent, "element_token": format!("tok-m{i}")}));
                }
            }
            _ => {}
        }
        if let Some(value) = &state.text_area {
            // #14056: the focused text area of a text editor.
            let area = json!({"element_index": 9, "role": "AXTextArea", "value": value,
                "parent_index": 0, "element_token": "tok-area"});
            if let Some(elements) = sc["elements"].as_array_mut() {
                elements.push(area);
            }
        }
        return json!({"ok": true, "result": snap});
    }
    if let (true, Some(windows)) = (name == "list_windows", &state.windows) {
        return json!({"ok": true, "result": {"structuredContent": {"windows": windows}}});
    }
    if name == "zoom" {
        // #13164: the 0.23.2 shape, a text line and one JPEG part.
        if state.secure_after_zoom {
            state.snapshot_mode = Some("secure");
        }
        state.readback_broken |= state.readback_broken_after_zoom;
        if state.zoom_refused {
            return json!({"ok": false, "code": "zoom_failed", "error": "capture failed",
                "result": {"content": [{"type": "image", "data": FAKE_PNG, "mimeType": "image/jpeg"}]}});
        }
        return json!({"ok": true, "result": {"content": [{"type": "text", "text": "Zoom region"},
            {"type": "image", "data": FAKE_PNG, "mimeType": "image/jpeg"}],
            "structuredContent": {"mime_type": "image/jpeg"}}});
    }
    if name == "check_permissions" {
        // #13162: the 0.23.2 read-only shape (booleans from the TCC preflights).
        return json!({"ok": true, "result": {"content": [{"type": "text", "text": "permissions"}],
            "structuredContent": {"accessibility": true, "screen_recording": false,
                "screen_recording_capturable": null, "direct_capture_status": "not_checked",
                "source": "daemon"}}});
    }
    if name == "verify_state" {
        // #13167: the 0.23.2 `VerifyStateOutput`; by default every predicate is satisfied.
        let n = args["expect"].as_array().map_or(0, Vec::len);
        let outcomes: Vec<Value> = (0..n)
            .map(|i| {
                json!({"index": i, "status": "satisfied", "unknown_reason": null,
                "observed_json": "{\"label\":\"Fixture secret label\"}"})
            })
            .collect();
        let sc = state.verify.clone().unwrap_or_else(|| {
            json!({"status": "satisfied", "stable": true, "elapsed_ms": 100, "samples": 2,
                "predicates": outcomes})
        });
        let text =
            json!({"type": "text", "text": "verify_state: satisfied after 2 sample(s) in 100 ms"});
        let mut content = vec![text];
        if state.snapshot_mode == Some("image_always")
            || args.get("include_screenshot") != Some(&json!(false))
        {
            content.push(json!({"type": "image", "data": FAKE_PNG, "mimeType": "image/png"}));
        }
        return json!({"ok": true, "result": {"content": content, "structuredContent": sc}});
    }
    let token = args.get("element_token").and_then(Value::as_str);
    if let Some(fixture) = state.fixture.as_mut() {
        if name == "click" && token == Some("tok-button") {
            fixture.press();
        } else if matches!(name, "type_text" | "set_value") && token == Some("tok-field") {
            let add = args
                .get("text")
                .or_else(|| args.get("value"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            let text = format!("{}{add}", fixture.text);
            fixture.set_text(&text);
        }
    }
    // #14056: an AX insert at the pid's focus, or a cmd+v, lands in the text area.
    let shared = &mut *state;
    if let Some(area) = shared.text_area.as_mut() {
        let cmd_v =
            name == "press_key" && args["key"] == json!("v") && args["modifiers"] == json!(["cmd"]);
        if name == "type_text" && token.is_none() {
            area.push_str(args["text"].as_str().unwrap_or_default());
        } else if let (true, Some(pasted)) = (cmd_v, &shared.paste_inserts) {
            area.push_str(pasted);
        }
    }
    let mut result = match &state.effect {
        Some(effect) => json!({"tool": name, "ok": true, "structuredContent": {"effect": effect}}),
        None => json!({"tool": name, "ok": true}),
    };
    if state.snapshot_mode == Some("image_always") {
        result["content"] = json!([{"type": "text", "text": "done"}]);
        result = with_capture(result, &args, true);
    }
    json!({"ok": true, "result": result})
}

/// Send one NDJSON request to `socket` and read one reply line.
pub fn ndjson_call(socket: &Path, request: &Value) -> Value {
    let mut stream = UnixStream::connect(socket).expect("connect");
    writeln!(stream, "{request}").expect("send");
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).expect("read");
    serde_json::from_str(&line).expect("reply json")
}

/// A short temp dir under `/tmp`: macOS caps `sun_path` at 104 bytes.
pub fn short_tmp() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("tc-")
        .tempdir_in("/tmp")
        .expect("temp dir")
}

/// Starts and stops a [`FakeDaemon`] in-process, as `open -a CuaDriver` would.
pub struct FakeLauncher {
    pub binary: String,
    pub daemon_version: String,
    pub fixture: Option<FixtureState>,
    pub daemon: Option<FakeDaemon>,
    pub starts: u32,
    pub stops: u32,
    pub manifests: Vec<String>,
    /// When set, `start` fails (a rescope cannot complete).
    pub fail_start: bool,
    /// When set, `owns` answers false (the pid does not serve the socket).
    pub disown: bool,
}

impl FakeLauncher {
    pub fn new(binary: &str, daemon_version: Option<&str>) -> FakeLauncher {
        FakeLauncher {
            binary: binary.to_owned(),
            daemon_version: daemon_version.unwrap_or(binary).to_owned(),
            fixture: None,
            daemon: None,
            starts: 0,
            stops: 0,
            manifests: Vec::new(),
            fail_start: false,
            disown: false,
        }
    }
}

impl trusty_computer::launcher::Launcher for FakeLauncher {
    fn binary_version(&mut self) -> Result<String, trusty_computer::driver::DriverError> {
        Ok(self.binary.clone())
    }
    fn start(
        &mut self,
        socket: &Path,
        manifest: &Path,
    ) -> Result<(), trusty_computer::driver::DriverError> {
        if self.fail_start {
            return Err(trusty_computer::driver::DriverError::Lifecycle(
                "fake launch failure".into(),
            ));
        }
        self.starts += 1;
        self.manifests
            .push(fs::read_to_string(manifest).expect("manifest written before start"));
        let _ = fs::remove_file(socket);
        self.daemon = Some(FakeDaemon::start(
            socket,
            &self.daemon_version,
            self.fixture.clone(),
        ));
        Ok(())
    }
    fn stop(
        &mut self,
        _socket: &Path,
        _pid: Option<u32>,
    ) -> Result<(), trusty_computer::driver::DriverError> {
        self.stops += 1;
        self.daemon = None;
        Ok(())
    }
    fn owns(&mut self, pid: u32, _socket: &Path) -> bool {
        !self.disown && pid == 4242 && self.daemon.is_some()
    }
}
