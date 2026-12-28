//! The live site check of `page_headers` (#14102, #14196): opt-in, because it
//! needs a Chromium, `node` and two more binaries.
//!
//! Real here: the `trusty-browser-mcp` binary, the broker, a sandboxed secrets
//! server started by `scripts/sandbox_secrets_console.sh` with its own
//! settings file, the shipped extension and a throwaway Chromium. Replaced:
//! Chrome's native messaging, by `tests/extension/lib/headers_relay.mjs`. It
//! uses no Keychain, no vault, profile or running service of the user, and an
//! invented value. If the sandboxed server ends early, nothing starts another
//! one and the check fails: `a_dead_secrets_server_is_never_replaced` shows
//! that without a browser, in every run.
//!
//! ```text
//! cargo build -p trusty-secrets -p trusty-console
//! cargo test -p trusty-browser --test parity_pages -- --ignored --nocapture in_a_real_browser
//! ```
//!
//! The two binaries are taken from beside `trusty-browser-mcp`, or from
//! `TRUSTY_LIVE_SECRETS_BIN` and `TRUSTY_LIVE_CONSOLE_BIN`.

use trusty_secrets::api::methods::method;
use trusty_secrets::granted::SOCKET_SUBPATH;
use trusty_secrets::server::OnDemandSecrets;
use trusty_secrets::store::config::MACHINE_CONFIG_SUBPATH;

use super::*;

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

fn launcher() -> std::process::Command {
    let mut command = std::process::Command::new("bash");
    command.arg(format!("{ROOT}/scripts/sandbox_secrets_console.sh"));
    command
}

/// The sandboxed server; dropping it stops what the launcher started.
struct Sandbox {
    _dir: tempfile::TempDir,
    root: std::path::PathBuf,
    launcher: std::process::Child,
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = launcher().arg("--stop").arg(&self.root).status();
        let _ = self.launcher.wait();
    }
}

fn binary(variable: &str, name: &str) -> std::path::PathBuf {
    let beside = Path::new(env!("CARGO_BIN_EXE_trusty-browser-mcp")).with_file_name(name);
    let path = std::env::var_os(variable).map_or(beside, Into::into);
    assert!(path.is_file(), "no {name}: build it or set {variable}");
    path
}

impl Sandbox {
    async fn start() -> Sandbox {
        let dir = tempfile::Builder::new()
            .prefix("tbl-")
            .tempdir_in("/tmp")
            .expect("tempdir");
        let root = fs::canonicalize(dir.path()).expect("canonical");
        let free = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
        let bind = free.local_addr().expect("address").to_string();
        drop(free);
        let launcher = launcher()
            .arg("--secrets-bin")
            .arg(binary("TRUSTY_LIVE_SECRETS_BIN", "trusty-secrets"))
            .arg("--console-bin")
            .arg(binary("TRUSTY_LIVE_CONSOLE_BIN", "trusty-console"))
            .arg("--dir")
            .arg(&root)
            .args(["--bind", &bind, "--projects", "1"])
            .stdin(Stdio::null())
            .spawn()
            .expect("the launcher runs");
        let sandbox = Sandbox {
            _dir: dir,
            root,
            launcher,
        };
        for _ in 0..600 {
            let up = UnixStream::connect(sandbox.socket()).await.is_ok();
            if up && sandbox.repo().join(".git").is_dir() {
                return sandbox;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("the sandboxed secrets server never answered");
    }

    fn home(&self) -> std::path::PathBuf {
        self.root.join("home")
    }

    fn repo(&self) -> std::path::PathBuf {
        self.root.join("projects/sandbox-1")
    }

    fn socket(&self) -> std::path::PathBuf {
        self.home().join(SOCKET_SUBPATH)
    }

    /// Write the settings file with `OPEN_KEY` listed for `sites`.
    fn list(&self, sites: &[&str]) {
        // #14102: the sandbox server's own constant, under the sandbox home.
        let file = self.home().join(MACHINE_CONFIG_SUBPATH);
        let text = format!(
            "secrets:\n  default_backend: file\n  header_sites:\n    trusty-sandbox/sandbox-1:\n      OPEN_KEY: {sites:?}\n"
        );
        fs::write(file, text).expect("settings");
    }

    async fn store(&self) {
        let client = OnDemandSecrets::at(self.socket()).with_program(self.root.join("none"));
        let params = serde_json::json!({"project": self.repo(), "key": "OPEN_KEY",
            "vault": "trusty/trusty-sandbox/sandbox-1", "value": CANARY});
        client.call(method::SET, params).await.expect("set");
    }
}

/// `headers_relay.mjs`: the browser.
struct Browser {
    _child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
}

impl Browser {
    fn start() -> Browser {
        let relay = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/extension/lib/headers_relay.mjs"
        );
        let mut child = Command::new("node")
            .arg(relay)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("node runs");
        Browser {
            stdin: child.stdin.take().expect("stdin"),
            lines: BufReader::new(child.stdout.take().expect("stdout")).lines(),
            _child: child,
        }
    }

    async fn hear(&mut self) -> Json {
        // The relay's worst case is 75 s: 55 s for the start, 5 s and 15 s to end the browser.
        let line = tokio::time::timeout(Duration::from_secs(80), self.lines.next_line());
        let line = line
            .await
            .expect("in time")
            .expect("read")
            .expect("the browser ended");
        Json::parse(line.as_bytes()).expect("json")
    }

    async fn ask(&mut self, line: String) -> Json {
        let line = format!("{line}\n");
        self.stdin.write_all(line.as_bytes()).await.expect("write");
        self.hear().await
    }

    /// Load a page of `origin`; the header its request carried, or `none`.
    async fn load(&mut self, origin: &str) -> String {
        let seen = self.ask(format!(r#"{{"go":"{origin}"}}"#)).await;
        s(&seen, "got").to_owned()
    }

    /// Hand the broker's next command to the extension and its answer back.
    async fn relay(&mut self, worker: &mut UnixStream, tab: i64) {
        let command = recv_json(worker).await;
        let done = self
            .ask(format!(r#"{{"command":{}}}"#, wire(&command)))
            .await;
        assert_eq!(done.get("ok"), Some(&Json::Bool(true)), "{}", wire(&done));
        let reply = format!(
            r#"{{"id":"{}","ok":true,"email":"{}","result":{},"tab":{tab}}}"#,
            s(&command, "id"),
            s(&command, "email"),
            wire(done.get("result").expect("result"))
        );
        send_json(worker, &reply).await;
    }
}

/// A listed origin gets the vault's value and no other origin does; an
/// unlisted one is refused, changes nothing on the tab, and gets the value
/// once the user lists it, so the check can fail.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs Chromium, node and the trusty-secrets and trusty-console binaries"]
async fn the_listed_site_gets_the_header_in_a_real_browser() {
    let sandbox = Sandbox::start().await;
    let mut browser = Browser::start();
    let ready = browser.hear().await;
    let (listed, unlisted) = (s(&ready, "listed"), s(&ready, "unlisted"));
    sandbox.list(&[listed]);
    sandbox.store().await;

    let dir = state_dir();
    let clock = Arc::new(Settable::default());
    clock.set(5000.0);
    let options = options(dir.path(), clock as Arc<dyn Monotonic>);
    let broker = Broker::start_with_secrets(options, sandbox.socket()).expect("start");
    let mut conns = replay(dir.path(), Some("select-reply")).await;
    let mut worker = conns.remove("worker").expect("worker");
    let mut agent = Agent::spawn(dir.path(), &sandbox.home(), &sandbox.repo());
    agent.ask("browser_connect", "{}").await;
    agent.hear().await;
    agent.ask("browser_select", r#"{"tab":8}"#).await;
    answer(&mut worker, PROBED).await;
    named(&mut worker).await;
    let line = Json::parse(agent.hear().await.as_bytes()).expect("json");
    let result = line.get("result").and_then(|r| r.get("structuredContent"));
    let lease = s(result.expect("result"), "lease").to_owned();
    let set = |origin: &str| {
        format!(
            r#"{{"lease":"{lease}","origin":"{origin}","headers":[{{"name":"{NAME}","value_ref":"secret://OPEN_KEY"}}]}}"#
        )
    };

    agent.ask("page_headers", &set(listed)).await;
    browser.relay(&mut worker, 8).await;
    let reply = agent.hear().await;
    assert!(reply.contains(r#""ok":true"#), "{reply}");
    assert_eq!(browser.load(listed).await, CANARY);
    assert_eq!(browser.load(unlisted).await, "none");

    agent.ask("page_headers", &set(unlisted)).await;
    let reply = agent.hear().await;
    println!("unlisted site: {reply}");
    for part in ["SecretRefused", "site_not_listed", "OPEN_KEY", unlisted] {
        assert!(reply.contains(part), "{part}: {reply}");
    }
    assert!(!reply.contains(CANARY), "{reply}");
    worker_quiet(&mut worker, "a refused set reached the extension").await;
    assert_eq!(browser.load(unlisted).await, "none");
    assert_eq!(browser.load(listed).await, CANARY, "the older set stays");

    // The user moves the site: the next set follows the file, no restart.
    sandbox.list(&[unlisted]);
    agent.ask("page_headers", &set(unlisted)).await;
    browser.relay(&mut worker, 8).await;
    let reply = agent.hear().await;
    assert!(reply.contains(r#""ok":true"#), "{reply}");
    assert_eq!(browser.load(unlisted).await, CANARY);
    assert_eq!(browser.load(listed).await, "none", "one set at a time");
    agent.ask("page_headers", &set(listed)).await;
    let reply = agent.hear().await;
    assert!(reply.contains("site_not_listed"), "{reply}");

    let audit = fs::read_to_string(dir.path().join("audit.jsonl")).expect("audit");
    assert!(!audit.contains(CANARY), "{audit}");
    assert!(!started(&sandbox.home()).exists(), "a second server");
    broker.close().await;
}

/// The live check's agent, with its secrets server gone between two calls: the
/// call fails, so the check would, and nothing starts another server.
/// Red without `SECRETS_EXTERNAL_ENV` in `Agent::spawn`: the stand-in runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dead_secrets_server_is_never_replaced() {
    let mut rig = rig().await;
    let home = rig.secrets.home.clone();
    let mut agent = Agent::spawn(rig.dir.path(), &home, &rig.secrets.repo);
    agent.ask("browser_connect", "{}").await;
    agent.hear().await;
    agent.ask("browser_select", r#"{"tab":8}"#).await;
    answer(&mut rig.worker, PROBED).await;
    named(&mut rig.worker).await;
    let line = Json::parse(agent.hear().await.as_bytes()).expect("json");
    let result = line.get("result").and_then(|r| r.get("structuredContent"));
    let lease = s(result.expect("result"), "lease").to_owned();
    let set = format!(
        r#"{{"lease":"{lease}","origin":"{SITE}","headers":[{{"name":"{NAME}","value_ref":"secret://OPEN_KEY"}}]}}"#
    );
    agent.ask("page_headers", &set).await;
    answer(&mut rig.worker, r#"{"active":1}"#).await;
    let reply = agent.hear().await;
    assert!(reply.contains(r#""ok":true"#), "{reply}");

    // What a killed server leaves: a socket file nobody answers.
    let socket = rig.secrets.socket();
    fs::remove_file(&socket).expect("unlink");
    drop(std::os::unix::net::UnixListener::bind(&socket).expect("bind"));
    agent.ask("page_headers", &set).await;
    let reply = agent.hear().await;
    assert!(!started(&home).exists(), "a server was started: {reply}");
    for part in ["SecretRefused", "vault_unavailable"] {
        assert!(reply.contains(part), "{part}: {reply}");
    }
    assert!(!reply.contains(r#""ok":true"#), "{reply}");
    worker_quiet(&mut rig.worker, "a failed set reached the extension").await;
    rig.broker.close().await;
}
