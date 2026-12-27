//! The fake `ta` and the request helper the `ta settings` route tests share
//! (#14069; first written for #14063 in `assistants_config.rs`).
//!
//! Why: `assistants_config.rs` and `assistants_projects.rs` drive the same
//! routes the same way; one copy keeps their fake `ta` identical.
//! What: [`fake_ta`] records its arguments under
//! `$TA_ASSISTANTS_DIR/.fake-ta/calls/<n>` and sources the case's
//! `respond.sh`; [`Case`] is a temp assistants root; [`call`] sends one
//! request through the production loopback guard.
//! Test: used by `tests/assistants_config.rs` and `tests/assistants_projects.rs`.
// Each test binary uses a different subset of these helpers.
#![allow(dead_code)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;
use trusty_console::server::{AppState, build_router, guard_loopback_listener};

/// Stands for the listener's own origin.
pub const SELF: &str = "self";

/// Stands for no `Origin` and the console page's read header (#14320).
pub const PAGE: &str = "page";

/// The fake `ta`, written once before any case spawns a process.
pub fn fake_ta() -> &'static Path {
    static BIN: OnceLock<(tempfile::TempDir, PathBuf)> = OnceLock::new();
    &BIN.get_or_init(|| {
        let dir = tempfile::tempdir().expect("tempdir");
        let bin = dir.path().join("ta");
        std::fs::write(
            &bin,
            "#!/bin/sh\n\
             d=\"$TA_ASSISTANTS_DIR/.fake-ta\"\n\
             n=$(ls \"$d/calls\" | wc -l | tr -d ' ')\n\
             printf '%s\\0' \"$@\" > \"$d/calls/$n\"\n\
             . \"$d/respond.sh\"\n",
        )
        .expect("write fake ta");
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        (dir, bin)
    })
    .1
}

/// One case: a temp assistants root with instance homes and a responder.
pub struct Case {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Case {
    /// Homes `ids` and `respond`, a shell fragment run with `ta`'s arguments.
    pub fn new(ids: &[&str], respond: &str) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("assistants");
        for id in ids {
            std::fs::create_dir_all(root.join(id)).expect("mkdir");
            std::fs::write(root.join(id).join("instructions.md"), "be helpful\n").expect("write");
        }
        let fake = root.join(".fake-ta");
        std::fs::create_dir_all(fake.join("calls")).expect("mkdir");
        std::fs::write(fake.join("respond.sh"), respond).expect("write respond");
        Self { _dir: dir, root }
    }

    pub fn state(&self) -> AppState {
        AppState::new(vec![])
            .with_assistants_root(self.root.clone())
            .with_assistants_ta_bin(fake_ta().to_path_buf())
    }

    /// What a responder wrote to `$d/<name>`, without the line end (#14392).
    pub fn note(&self, name: &str) -> Option<String> {
        let text = std::fs::read_to_string(self.root.join(".fake-ta").join(name)).ok()?;
        text.strip_suffix('\n').map(str::to_owned)
    }

    /// Every `ta` call's arguments, in call order.
    pub fn calls(&self) -> Vec<Vec<String>> {
        let dir = self.root.join(".fake-ta/calls");
        let mut found: Vec<(usize, Vec<String>)> = std::fs::read_dir(&dir)
            .expect("read calls")
            .map(|e| {
                let path = e.expect("entry").path();
                let n = path.file_name().and_then(|n| n.to_str()).expect("name");
                let raw = std::fs::read(&path).expect("read call");
                let args = raw
                    .split(|b| *b == 0)
                    .filter(|a| !a.is_empty())
                    .map(|a| String::from_utf8(a.to_vec()).expect("utf8"))
                    .collect();
                (n.parse().expect("number"), args)
            })
            .collect();
        found.sort();
        found.into_iter().map(|(_, args)| args).collect()
    }
}

/// `method uri` with `body` and `origin` ([`SELF`], [`PAGE`] or a literal) on
/// the loopback listener.
pub async fn call(
    state: AppState,
    method: &str,
    uri: &str,
    body: Option<&str>,
    origin: Option<&str>,
) -> (StatusCode, Value) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let host = listener.local_addr().expect("addr").to_string();
    let router = guard_loopback_listener(build_router(state), &listener).expect("loopback guard");
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", host.clone())
        .header("content-type", "application/json");
    if origin == Some(PAGE) {
        req = req.header("x-ta-console-read", "1");
    } else if let Some(origin) = origin {
        let origin = if origin == SELF {
            format!("http://{host}")
        } else {
            origin.to_owned()
        };
        req = req.header("origin", origin);
    }
    let resp = router
        .oneshot(
            req.body(Body::from(body.unwrap_or_default().to_owned()))
                .expect("request"),
        )
        .await
        .expect("router response");
    let status = resp.status();
    let bytes = resp.into_body().collect().await.expect("body").to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or_else(|e| {
        panic!(
            "{status}: not JSON ({e}): {}",
            String::from_utf8_lossy(&bytes)
        )
    });
    (status, value)
}

/// A responder printing `answer` for every call.
pub fn respond(answer: &Value) -> String {
    format!("printf '%s' '{answer}'\n")
}

/// A responder that refuses with `message`, as `ta` does on exit 2.
pub fn refuse(message: &str) -> String {
    format!("printf 'Error: %s\\n' '{message}' >&2\nexit 2\n")
}

pub fn words(raw: &[&str]) -> Vec<String> {
    raw.iter().map(|w| (*w).to_owned()).collect()
}
