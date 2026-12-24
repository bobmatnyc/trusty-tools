//! An in-process secrets server for the `page_headers` tests (#14102).
//!
//! It serves an in-memory backend on the usual socket path under a temporary
//! home, so nothing reaches the Keychain, the user's vault or its service. The
//! home is under `/tmp`: a socket path has room for about 100 bytes. A
//! `SiteGate` holds the site rules in front of it: no key goes anywhere until a
//! test lists it.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::oneshot;
use trusty_secrets::api::methods::{ExecGrantRequest, method};
use trusty_secrets::granted::SOCKET_SUBPATH;
use trusty_secrets::server::{
    BackendFactory, OnDemandSecrets, PROJECT_FIELD, ServerSettings, serve_with_agent_callers,
};
use trusty_secrets::store::{ControlItem, MemoryBackend, SecretBackend};
use trusty_secrets::{BackendId, SecretKey, SecretsError, SiteOrigin, VaultName};

#[path = "site_gate.rs"]
mod site_gate;
use site_gate::SiteGate;

const VAULT: &str = "trusty/acme/web";

pub struct Secrets {
    /// `HOME` of a process that must find this server.
    pub home: PathBuf,
    /// The checkout whose vault holds the keys.
    pub repo: PathBuf,
    /// The site list and the requests seen.
    pub gate: Arc<SiteGate>,
    backend: Arc<MemoryBackend>,
    _tmp: tempfile::TempDir,
    _stop: oneshot::Sender<()>,
}

fn git(repo: &Path, args: &[&str]) {
    let ran = Command::new("git").arg("-C").arg(repo).args(args).status();
    assert!(ran.expect("git runs").success());
}

fn key(name: &str) -> SecretKey {
    SecretKey::new(name).expect("key")
}

impl Secrets {
    /// A server holding `keys`; every caller counts as an agent.
    pub async fn start(keys: &[(&str, &str)]) -> Secrets {
        let tmp = tempfile::Builder::new()
            .prefix("tbh-")
            .tempdir_in("/tmp")
            .expect("tempdir");
        let home = std::fs::canonicalize(tmp.path()).expect("canonical");
        let repo = home.join("repo");
        std::fs::create_dir(&repo).expect("mkdir");
        git(&repo, &["init", "-q"]);
        let origin = "https://github.com/Acme/Web.git";
        git(&repo, &["remote", "add", "origin", origin]);
        let settings = ServerSettings::new(
            home.join(SOCKET_SUBPATH).with_file_name("real.sock"),
            home.join("index"),
            home.join("machine.yaml"),
            Duration::from_secs(60),
        );
        let pin = "secrets:\n  default_backend: keychain\n";
        std::fs::write(&settings.machine_config, pin).expect("config");
        let backend = Arc::new(MemoryBackend::new());
        let served = Arc::clone(&backend);
        // The `keychain` id opens the memory backend; nothing else opens.
        let backends: BackendFactory = Arc::new(move |id: &BackendId| match id.as_str() {
            BackendId::KEYCHAIN => Ok(Arc::clone(&served) as Arc<dyn SecretBackend>),
            _ => Err(SecretsError::UnknownBackend {
                backend: id.to_string(),
            }),
        });
        let (stop, stopped) = oneshot::channel::<()>();
        let done = async move {
            let _ = stopped.await;
        };
        let (front, real) = (home.join(SOCKET_SUBPATH), settings.socket.clone());
        tokio::spawn(serve_with_agent_callers(settings, backends, done));
        let started = tokio::task::spawn_blocking(move || SiteGate::start(&front, &real));
        let gate = started.await.expect("gate");
        let secrets = Secrets {
            home,
            repo,
            gate,
            backend,
            _tmp: tmp,
            _stop: stop,
        };
        for (name, value) in keys {
            let params = json!({"project": secrets.repo, "vault": VAULT, "key": name,
                "value": value});
            secrets.call(method::SET, params).await.expect("set");
        }
        secrets
    }

    pub fn socket(&self) -> PathBuf {
        self.home.join(SOCKET_SUBPATH)
    }

    /// One call; `Err` is the server's error kind, or its text without one.
    async fn call(&self, name: &str, params: Value) -> Result<Value, String> {
        // The program does not exist: a dead server is never started for real.
        let client = OnDemandSecrets::at(self.socket()).with_program(self.home.join("none"));
        client.call(name, params).await.map_err(|e| match e {
            trusty_secrets::server::ClientError::Rpc(f) => match f.kind {
                Some(kind) => kind.as_str().to_owned(),
                None => f.message,
            },
            other => other.to_string(),
        })
    }

    /// A one-shot grant of `name` for `origin` and this test process, as the MCP side asks for it.
    pub async fn grant(&self, name: &str, origin: &str) -> String {
        self.mint(name, Some(origin)).await
    }

    // Not every test binary that includes this file uses it.
    #[allow(dead_code)]
    /// A grant that names no site, as `tm secrets run` makes it.
    pub async fn siteless(&self, name: &str) -> String {
        self.mint(name, None).await
    }

    async fn mint(&self, name: &str, origin: Option<&str>) -> String {
        let mut request = ExecGrantRequest::new(std::process::id(), [key(name)], 600).one_shot();
        if let Some(origin) = origin {
            request = request.for_destination(SiteOrigin::new(origin).expect("origin"));
        }
        let mut params = serde_json::to_value(&request).expect("params");
        params[PROJECT_FIELD] = self.repo.to_str().expect("utf-8").into();
        let reply = self.call(method::GRANT, params).await.expect("grant");
        reply["token"].as_str().expect("token").to_owned()
    }

    /// Read `name` for `origin` with `token` as the broker would; `Err` is the refusal's kind.
    pub async fn read(&self, name: &str, origin: &str, token: &str) -> Result<Value, String> {
        let params = json!({"token": token, "key": name, "destination": origin});
        self.call(method::RESOLVE, params).await
    }

    /// The owner denies `name` to agents.
    pub fn deny(&self, name: &str) {
        let vault = VaultName::new(VAULT).expect("vault");
        self.backend
            .set_control_item(ControlItem::AgentDeny, &vault, Some(&key(name)), true)
            .expect("deny");
    }
}
