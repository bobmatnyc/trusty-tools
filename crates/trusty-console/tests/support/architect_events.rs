//! The production Architect dashboard mount, served on a real loopback
//! socket over a temp copy of the fixture store, and a raw SSE client (#13508).

// Two test binaries include this file and neither uses all of it.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use trusty_architect::dashboard::serve::Dashboard;
use trusty_architect::dashboard::serve::live_views::EnvFn;
use trusty_console::architect_dashboard::events::closing_streams;
use trusty_console::architect_dashboard::mount::{Mount, MountConfig, build};
use trusty_console::server::{AppState, build_router, guard_loopback_listener};

/// The bound on every wait.
pub const LIMIT: Duration = Duration::from_secs(10);
/// The route under test.
pub const EVENTS: &str = "/api/architect/events";

fn copy_tree(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).expect("mkdir");
    for entry in std::fs::read_dir(src).expect("read_dir") {
        let entry = entry.expect("entry");
        let to = dst.join(entry.file_name());
        if entry.file_type().expect("type").is_dir() {
            copy_tree(&entry.path(), &to);
        } else {
            std::fs::copy(entry.path(), &to).expect("copy");
        }
    }
}

/// A temp copy of the fixture checkout under `dir`.
pub fn checkout(dir: &Path) -> PathBuf {
    let checkout = dir.join("architect");
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../trusty-architect/tests/fixtures/serve/tree");
    copy_tree(&fixture, &checkout);
    std::fs::write(checkout.join("local/cli-profiles.json"), "{\"tools\": {}}")
        .expect("profile table");
    checkout
}

/// The console router over a built mount.
pub struct Rig {
    /// The router behind the production loopback guard.
    pub app: Router,
    /// The router with no listener guard.
    pub ungated: Router,
    /// The guarded listener's `Host`.
    pub host: String,
    pub dash: Arc<Dashboard>,
    /// The temp store root.
    pub store: PathBuf,
    state: AppState,
    listener: TcpListener,
    _dir: tempfile::TempDir,
}

impl Rig {
    pub async fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let checkout = checkout(dir.path());
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let store = checkout.join("store");
        let cfg = MountConfig {
            store_root: store.clone(),
            checkout,
        };
        // Only temp paths: no host config is read.
        let home = dir.path().join("home").to_string_lossy().into_owned();
        let mpm = dir.path().join("mpm").to_string_lossy().into_owned();
        let env: EnvFn = Arc::new(move |k: &str| match k {
            "HOME" => Some(home.clone()),
            "TRUSTY_MPM_ROOT" => Some(mpm.clone()),
            _ => None,
        });
        let (page, port) = (dir.path().join("page"), addr.port());
        let dash = tokio::task::spawn_blocking(move || build(&cfg, &page, port, env))
            .await
            .expect("build task")
            .expect("the dashboard builds");
        let dash = Arc::new(dash);
        let state =
            AppState::new(Vec::new()).with_architect_dashboard(Mount::Ready(Arc::clone(&dash)));
        let ungated = build_router(state.clone());
        let app = guard_loopback_listener(ungated.clone(), &listener).expect("loopback guard");
        Self {
            app,
            ungated,
            host: addr.to_string(),
            dash,
            store,
            state,
            listener,
            _dir: dir,
        }
    }

    /// Serves the rig as `serve_listeners` serves a loopback listener, with
    /// the shutdown wrapper `run_serve` uses.
    pub fn serve(self) -> Served {
        let (stop, stopped) = watch::channel(false);
        let shutdown = closing_streams(&self.state, move || {
            let mut stopped = stopped.clone();
            async move {
                let _ = stopped.wait_for(|s| *s).await;
            }
        });
        let shutdown = shutdown();
        let (listener, app) = (self.listener, self.app);
        let task = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(shutdown)
                .await
        });
        Served {
            host: self.host,
            dash: self.dash,
            store: self.store,
            stop,
            task,
            _dir: self._dir,
        }
    }
}

/// A served rig.
pub struct Served {
    pub host: String,
    pub dash: Arc<Dashboard>,
    pub store: PathBuf,
    /// Sending `true` starts the graceful shutdown.
    pub stop: watch::Sender<bool>,
    pub task: JoinHandle<std::io::Result<()>>,
    _dir: tempfile::TempDir,
}

impl Served {
    /// A client whose stream has opened.
    pub async fn client(&self) -> Client {
        let mut c = Client::send(&self.host, EVENTS).await;
        assert!(
            c.until("retry: 3000\n: open\n\n").await,
            "no stream: {}",
            c.seen
        );
        c
    }

    /// Waits until `n` streams are open.
    pub async fn clients(&self, n: usize) {
        let end = Instant::now() + LIMIT;
        while self.dash.event_clients() != n {
            assert!(Instant::now() < end, "never reached {n} open streams");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }
}

/// One raw HTTP/1.1 connection and all it has received.
pub struct Client {
    conn: TcpStream,
    pub seen: String,
}

impl Client {
    pub async fn send(host: &str, path: &str) -> Self {
        let mut conn = TcpStream::connect(host).await.expect("connect");
        // `close`: the end of the response is then the end of the connection.
        let req = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
        conn.write_all(req.as_bytes()).await.expect("send");
        Self {
            conn,
            seen: String::new(),
        }
    }

    /// Reads until `text` has arrived; `false` when the server closed first.
    /// Panics after [`LIMIT`].
    pub async fn until(&mut self, text: &str) -> bool {
        let read = async {
            let mut buf = [0_u8; 4096];
            while !self.seen.contains(text) {
                let n = self.conn.read(&mut buf).await.expect("read");
                if n == 0 {
                    return false;
                }
                self.seen.push_str(&String::from_utf8_lossy(&buf[..n]));
            }
            true
        };
        tokio::time::timeout(LIMIT, read)
            .await
            .unwrap_or_else(|_| panic!("{text:?} never came"))
    }
}
