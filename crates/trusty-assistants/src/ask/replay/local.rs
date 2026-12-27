//! The local-only model guard of a replay (#14169).
//!
//! Why: the owner ruled that recorded conversation text reaches only a model
//! running on this Mac. A loopback address does not prove that: an SSH tunnel
//! listens on one too, and Ollama itself forwards its cloud models.
//! What: [`LocalEndpoint`] is an Ollama API root on a literal loopback
//! address plus a model name. [`Guard::admit`] passes only when exactly one
//! process listens on the port, it is `ollama`, and it says the model has no
//! remote host. The guard is then the replay's only [`InferenceAdapter`]: it
//! looks the listener up again before each request and refuses for good once
//! that is not the admitted process. It holds no other provider.
//! Test: `super::super::tests::replay_local_tests` — the whole module.

use std::net::IpAddr;
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::llm::{ChatRequest, ChatResponse, InferenceAdapter, InferenceError};
use trusty_common::inference::{ProviderCapabilities, ProviderId, capabilities};

/// The one process name accepted as a local model server.
// #14169: other servers stay out until each is shown not to forward requests.
const LOCAL_SERVER: &str = "ollama";

/// Bound on the listener lookup and on the model check.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

/// Why the guard refused; no variant carries record text or a URL.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LocalRefusal {
    /// The base URL is not a plain `http` API root.
    #[error("the model endpoint is not usable: {0}")]
    Endpoint(&'static str),
    /// The host is not a literal loopback address.
    #[error("the model endpoint host `{0}` is not a literal loopback address such as 127.0.0.1")]
    NotLoopback(String),
    /// Nothing listens on the port.
    #[error("nothing listens on port {0}")]
    NoListener(u16),
    /// More than one process listens on the port.
    #[error("more than one process listens on port {port}: {found}")]
    ManyListeners {
        /// The port.
        port: u16,
        /// Each listener found.
        found: String,
    },
    /// The listener is not a known local model server.
    #[error("port {port} is served by {found}, not by a local `ollama` server")]
    NotAModelServer {
        /// The port.
        port: u16,
        /// The listener found.
        found: Listener,
    },
    /// The listener is no longer the admitted process.
    #[error("the listener on port {port} changed during the replay from {was} to {found}")]
    Changed {
        /// The port.
        port: u16,
        /// The admitted listener.
        was: Listener,
        /// The listener found now.
        found: Listener,
    },
    /// The lookup failed, timed out, or is not supported here.
    #[error("the listener lookup failed: {0}")]
    Lookup(String),
    /// The server runs the model on a remote host, or did not say.
    #[error("the model is not proven local: {0}")]
    Model(String),
}

/// One listening process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listener {
    /// The process id.
    pub pid: u32,
    /// The kernel's name for the process.
    pub name: String,
}

impl std::fmt::Display for Listener {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "`{}` (pid {})", self.name, self.pid)
    }
}

/// An Ollama API root on this machine, and the model to run there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalEndpoint {
    root: reqwest::Url,
    port: u16,
    model: String,
}

impl LocalEndpoint {
    /// Parse `base_url` (such as `http://127.0.0.1:11434`) and `model`.
    ///
    /// What: refuses anything but `http` on a literal loopback IP with no
    /// path, user name, query or fragment. `localhost` is refused, since it
    /// may resolve to more than one address. A model tagged as an Ollama
    /// cloud model is refused.
    /// Test: `super::super::tests::replay_local_tests::only_a_plain_loopback_api_root_is_an_endpoint`.
    pub fn new(base_url: &str, model: &str) -> Result<Self, LocalRefusal> {
        let root =
            reqwest::Url::parse(base_url).map_err(|_| LocalRefusal::Endpoint("it is not a URL"))?;
        let host = root.host_str().unwrap_or_default();
        let ip = host.trim_matches(['[', ']']).parse::<IpAddr>();
        if !ip.is_ok_and(|ip| ip.is_loopback()) {
            return Err(LocalRefusal::NotLoopback(host.to_string()));
        }
        if root.scheme() != "http" {
            return Err(LocalRefusal::Endpoint("its scheme is not http"));
        }
        let extra = !root.username().is_empty()
            || root.password().is_some()
            || root.query().is_some()
            || root.fragment().is_some()
            || root.path() != "/";
        if extra {
            return Err(LocalRefusal::Endpoint(
                "give only http, the address and the port",
            ));
        }
        let port = root
            .port_or_known_default()
            .ok_or(LocalRefusal::Endpoint("it names no port"))?;
        let model = model.trim();
        if model.is_empty() {
            return Err(LocalRefusal::Model("no model is named".into()));
        }
        if model.to_lowercase().ends_with("cloud") {
            return Err(LocalRefusal::Model(format!(
                "`{model}` is an Ollama cloud model"
            )));
        }
        Ok(Self {
            root,
            port,
            model: model.to_string(),
        })
    }

    /// The model's name, as the server knows it.
    pub fn model(&self) -> &str {
        &self.model
    }

    /// The `[ask] model` slug of this endpoint's model.
    pub(super) fn slug(&self) -> String {
        format!("local/{}", self.model)
    }

    /// The URL of `path` on this endpoint.
    fn url(&self, path: &str) -> reqwest::Url {
        let mut url = self.root.clone();
        url.set_path(path);
        url
    }
}

/// Finds the processes listening on a TCP port, whatever address or user.
#[async_trait]
pub(crate) trait ListenerLookup: Send + Sync {
    /// Every listening socket's process on `port`; an `Err` is a refusal.
    async fn listeners(&self, port: u16) -> Result<Vec<Listener>, String>;
}

/// The macOS lookup, over `netstat`.
///
/// Why `netstat` and not `lsof`: an unprivileged `lsof` omits other users'
/// sockets, so it would miss another user's tunnel on the same port.
pub(super) struct SystemListeners;

#[async_trait]
impl ListenerLookup for SystemListeners {
    async fn listeners(&self, port: u16) -> Result<Vec<Listener>, String> {
        if !cfg!(target_os = "macos") {
            return Err("it is supported on macOS only".into());
        }
        let run = tokio::process::Command::new("/usr/sbin/netstat")
            .args(["-anv", "-p", "tcp"])
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output();
        let out = tokio::time::timeout(LOOKUP_TIMEOUT, run)
            .await
            .map_err(|_| "netstat timed out".to_string())?
            .map_err(|e| format!("netstat did not run: {e}"))?;
        if !out.status.success() {
            return Err(format!("netstat failed: {}", out.status));
        }
        parse_netstat(&String::from_utf8_lossy(&out.stdout), port)
    }
}

/// The listeners on `port` in `netstat -anv -p tcp` output.
///
/// What: a listening row holds its local address in column 4 and, after
/// `LISTEN` and four counters, `name:pid`; a name may hold spaces. A
/// listening row that does not parse is an error, whatever its port.
/// Test: `super::super::tests::replay_local_tests::netstat_rows_parse_or_fail_closed`.
pub(crate) fn parse_netstat(text: &str, port: u16) -> Result<Vec<Listener>, String> {
    let bad = || "a netstat row has no readable address or owner".to_string();
    let mut found = Vec::new();
    for row in text.lines() {
        let cols: Vec<&str> = row.split_whitespace().collect();
        let Some(state) = cols.iter().position(|c| *c == "LISTEN") else {
            continue;
        };
        let at = cols
            .get(3)
            .and_then(|a| a.rsplit_once('.'))
            .and_then(|(_, p)| p.parse::<u16>().ok())
            .ok_or_else(bad)?;
        if at != port {
            continue;
        }
        let owner = cols.get(state + 5..).ok_or_else(bad)?;
        let end = owner
            .iter()
            .position(|c| {
                c.rsplit_once(':')
                    .is_some_and(|(_, pid)| pid.parse::<u32>().is_ok())
            })
            .ok_or_else(bad)?;
        let owner = owner[..=end].join(" ");
        let (name, pid) = owner.rsplit_once(':').ok_or_else(bad)?;
        let pid = pid.parse().map_err(|_| bad())?;
        found.push(Listener {
            pid,
            name: name.to_string(),
        });
    }
    Ok(found)
}

/// The requests a guard makes of an admitted server.
#[async_trait]
pub(crate) trait LocalServer: Send + Sync {
    /// The server's own description of the model; carries no record text.
    async fn show(&self) -> Result<Value, String>;
    /// One chat request.
    async fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, InferenceError>;
}

/// [`LocalServer`] over HTTP on one [`LocalEndpoint`].
///
/// Why not the shared OpenAI-compatible adapter: its client follows redirects
/// and obeys `HTTP_PROXY`, and either would send record text off the endpoint.
/// Test: `super::super::tests::replay_local_tests::the_http_server_never_follows_a_redirect`,
/// `super::super::tests::replay_local_tests::the_http_server_ignores_every_proxy_variable`.
pub(crate) struct OllamaHttp {
    endpoint: LocalEndpoint,
    http: reqwest::Client,
}

impl OllamaHttp {
    pub(crate) fn new(endpoint: LocalEndpoint) -> Result<Self, reqwest::Error> {
        // #14169: no proxy and no redirect, so a request reaches only the port.
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self { endpoint, http })
    }
}

#[async_trait]
impl LocalServer for OllamaHttp {
    async fn show(&self) -> Result<Value, String> {
        let reply = self
            .http
            .post(self.endpoint.url("/api/show"))
            .timeout(LOOKUP_TIMEOUT)
            .json(&json!({"model": self.endpoint.model}))
            .send()
            .await
            .map_err(|_| "the server did not answer /api/show".to_string())?;
        if !reply.status().is_success() {
            return Err(format!("/api/show answered {}", reply.status()));
        }
        reply
            .json()
            .await
            .map_err(|_| "/api/show did not answer JSON".to_string())
    }

    async fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, InferenceError> {
        let mut request = request.clone();
        request.model.clone_from(&self.endpoint.model);
        // #14169: no error carries the reply body, which could echo the request.
        let transport = |e: reqwest::Error| InferenceError::Transport(e.to_string());
        let reply = self
            .http
            .post(self.endpoint.url("/v1/chat/completions"))
            .json(&request)
            .send()
            .await
            .map_err(transport)?;
        let status = reply.status();
        if !status.is_success() {
            return Err(InferenceError::Api {
                status: status.as_u16(),
                body: String::new(),
            });
        }
        reply.json().await.map_err(transport)
    }
}

/// How a guarded run went wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Stopped {
    /// The guard refused; every later request is refused too.
    Refused(LocalRefusal),
    /// The last local request failed or never finished.
    CallFailed(String),
}

/// The admitted endpoint, and the only adapter a replay runs on.
pub(super) struct Guard {
    port: u16,
    admitted: Listener,
    lookup: Arc<dyn ListenerLookup>,
    server: Arc<dyn LocalServer>,
    stopped: Mutex<Option<Stopped>>,
    /// The tool calls the model answered with, in order; `None` until the
    /// first request.
    // #14169: read here, since the engine calls tools of its own accord too.
    asked: Mutex<Option<Vec<AskedCall>>>,
}

/// One tool call as the model wrote it, whether such a tool exists or not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AskedCall {
    pub(super) name: String,
    /// The arguments as sent; they may be no JSON.
    pub(super) args: String,
}

impl Guard {
    /// Prove `endpoint` local, or refuse.
    /// Test: `super::super::tests::replay_local_tests::every_unproven_listener_is_refused_with_no_model_call`,
    /// `super::super::tests::replay_local_tests::a_model_not_shown_to_be_local_is_refused`.
    pub(super) async fn admit(
        endpoint: &LocalEndpoint,
        lookup: Arc<dyn ListenerLookup>,
        server: Arc<dyn LocalServer>,
    ) -> Result<Self, LocalRefusal> {
        let port = endpoint.port;
        let admitted = sole_model_server(lookup.as_ref(), port).await?;
        let shown = server.show().await.map_err(LocalRefusal::Model)?;
        let Some(shown) = shown.as_object() else {
            return Err(LocalRefusal::Model("/api/show answered no object".into()));
        };
        // #14169: Ollama sets these on a model it forwards to another host.
        let remote = ["remote_host", "remote_model"]
            .iter()
            .any(|key| shown.get(*key).is_some_and(|v| v != "" && !v.is_null()));
        if remote {
            return Err(LocalRefusal::Model(format!(
                "`{}` runs on a remote host",
                endpoint.model
            )));
        }
        // #14169: Ollama 0.24.0 fills `details.format` from the stored model's
        // own config (`server/routes.go`, `GetModelInfo`); no format, no proof.
        let format = shown.get("details").and_then(|d| d.get("format"));
        if format.and_then(Value::as_str).is_none_or(str::is_empty) {
            return Err(LocalRefusal::Model(
                "/api/show names no stored model format".into(),
            ));
        }
        Ok(Self {
            port,
            admitted,
            lookup,
            server,
            stopped: Mutex::new(None),
            asked: Mutex::new(None),
        })
    }

    /// The model's own tool calls; `None` when no request was sent.
    pub(super) fn asked(&self) -> Option<Vec<AskedCall>> {
        self.asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Keep the tool calls of `reply`.
    fn keep(&self, reply: &ChatResponse) {
        let calls = reply.first_tool_calls().iter().map(|call| AskedCall {
            name: call.function.name.clone(),
            args: call.function.arguments.clone(),
        });
        self.asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert_default()
            .extend(calls);
    }

    /// What stopped the run, when anything did.
    pub(super) fn stopped(&self) -> Option<Stopped> {
        self.stopped
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn set(&self, stopped: Option<Stopped>) {
        *self.stopped.lock().unwrap_or_else(PoisonError::into_inner) = stopped;
    }

    /// The admitted process still is the port's one listener.
    async fn recheck(&self) -> Result<(), LocalRefusal> {
        let found = sole_listener(self.lookup.as_ref(), self.port).await?;
        if found != self.admitted {
            return Err(LocalRefusal::Changed {
                port: self.port,
                was: self.admitted.clone(),
                found,
            });
        }
        Ok(())
    }
}

/// The one process listening on `port`; its IPv4 and IPv6 sockets count once.
async fn sole_listener(lookup: &dyn ListenerLookup, port: u16) -> Result<Listener, LocalRefusal> {
    let mut found = lookup.listeners(port).await.map_err(LocalRefusal::Lookup)?;
    found.sort_by_key(|l| l.pid);
    found.dedup();
    if found.len() > 1 {
        let found: Vec<String> = found.iter().map(ToString::to_string).collect();
        return Err(LocalRefusal::ManyListeners {
            port,
            found: found.join(", "),
        });
    }
    found.pop().ok_or(LocalRefusal::NoListener(port))
}

/// [`sole_listener`], refused unless it is [`LOCAL_SERVER`].
async fn sole_model_server(
    lookup: &dyn ListenerLookup,
    port: u16,
) -> Result<Listener, LocalRefusal> {
    let found = sole_listener(lookup, port).await?;
    if found.name != LOCAL_SERVER {
        return Err(LocalRefusal::NotAModelServer { port, found });
    }
    Ok(found)
}

/// `chat_stream` keeps the trait's default, which goes through `chat`, so no
/// request passes the guard by.
#[async_trait]
impl InferenceAdapter for Guard {
    fn name(&self) -> &str {
        "replay-local"
    }

    fn capabilities(&self) -> &ProviderCapabilities {
        capabilities(ProviderId::Local)
    }

    async fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, InferenceError> {
        // #14169: a refusal is final, even if the first listener comes back.
        if let Some(Stopped::Refused(refusal)) = self.stopped() {
            return Err(InferenceError::Provider(refusal.to_string()));
        }
        // #14169: set first, so an ask timeout in the recheck or the request
        // counts as a failed local call.
        self.set(Some(Stopped::CallFailed("no answer in time".into())));
        if let Err(refusal) = self.recheck().await {
            let text = refusal.to_string();
            self.set(Some(Stopped::Refused(refusal)));
            return Err(InferenceError::Provider(text));
        }
        let reply = self.server.chat(request).await;
        if let Ok(reply) = &reply {
            self.keep(reply);
        }
        self.set(reply.as_ref().err().map(|e| {
            Stopped::CallFailed(match e {
                InferenceError::Api { status, .. } => format!("HTTP status {status}"),
                InferenceError::Transport(_) => "no usable answer".into(),
                _ => "the request failed".into(),
            })
        }));
        reply
    }
}
