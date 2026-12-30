//! The tm daemon as the binding source, over tm's socket (#14699).
//!
//! Why: a binding file or a caller-written record is writable by the agent it
//! would bind (same uid). The tm daemon's in-memory registry is not, so the
//! answer comes from tm, and only from a server proven to be tm.
//! What: [`TmBindingSource`] dials the socket per call, refuses a server whose
//! uid differs, whose peer pid the kernel will not name, or whose executable
//! is not one of the policy's `tm_exes` (the peer-pid technique of
//! `commands::stop_sandbox::socket_owner_pid`), then sends one JSON-RPC frame
//! and reads one. Every failure is a [`BindingError`]. A change of the tm
//! server's (pid, start time) is logged, and every answer learned after it is
//! marked `rebound`.
//! Test: `tm_source_refuses_a_server_that_is_not_tm`,
//! `tm_source_round_trips_a_binding_lookup_with_a_proven_server`.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, BufReader};
use trusty_secrets::ancestry::ProcessTable;

use super::engine::canonical;
use super::{
    Access, BindingAnswer, BindingError, BindingSource, ChainLink, GrantAnswer,
    METHOD_BINDING_LOOKUP, METHOD_GRANT_CHECK, ScopePolicy,
};

/// The largest answer frame read from tm.
const MAX_ANSWER_BYTES: u64 = 64 * 1024;

/// The tm client.
pub struct TmBindingSource {
    socket: PathBuf,
    tm_exes: Vec<PathBuf>,
    timeout: Duration,
    procs: Arc<dyn ProcessTable>,
    server: parking_lot::Mutex<Option<ChainLink>>,
    rebound: AtomicBool,
}

impl TmBindingSource {
    /// A client for the policy's tm socket and executables.
    pub fn new(policy: &ScopePolicy, procs: Arc<dyn ProcessTable>) -> Self {
        Self {
            socket: policy.tm_socket.clone(),
            tm_exes: policy.tm_exes.iter().map(|p| canonical(p)).collect(),
            timeout: policy.tm_timeout,
            procs,
            server: parking_lot::Mutex::new(None),
            rebound: AtomicBool::new(false),
        }
    }

    /// One exchange with a proven tm server, bounded by the policy timeout.
    async fn call<T: DeserializeOwned>(
        &self,
        method: &str,
        params: Value,
    ) -> Result<T, BindingError> {
        tokio::time::timeout(self.timeout, self.exchange(method, params))
            .await
            .map_err(|_| BindingError::Timeout)?
    }

    async fn exchange<T: DeserializeOwned>(
        &self,
        method: &str,
        params: Value,
    ) -> Result<T, BindingError> {
        let mut stream = tokio::net::UnixStream::connect(&self.socket)
            .await
            .map_err(|e| BindingError::Unreachable(format!("{}: {e}", self.socket.display())))?;
        self.prove(&stream)?;
        let request = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        trusty_common::uds::write_frame(&mut stream, &request)
            .await
            .map_err(|e| BindingError::Unreachable(format!("write: {e}")))?;
        let mut frame = Vec::new();
        let mut reader = BufReader::new(tokio::io::AsyncReadExt::take(stream, MAX_ANSWER_BYTES));
        reader
            .read_until(b'\n', &mut frame)
            .await
            .map_err(|e| BindingError::Unreachable(format!("read: {e}")))?;
        let response: Value =
            serde_json::from_slice(&frame).map_err(|e| BindingError::Malformed(e.to_string()))?;
        if let Some(error) = response.get("error").filter(|e| !e.is_null()) {
            let message = error["message"]
                .as_str()
                .unwrap_or("error without a message");
            return Err(BindingError::Refused(message.to_string()));
        }
        let result = response.get("result").cloned().unwrap_or(Value::Null);
        serde_json::from_value(result).map_err(|e| BindingError::Malformed(e.to_string()))
    }

    /// Refuse a server that is not the tm daemon; note an identity change.
    fn prove(&self, stream: &tokio::net::UnixStream) -> Result<(), BindingError> {
        trusty_common::uds::ensure_peer_is_self(stream)
            .map_err(|e| BindingError::Identity(format!("peer uid: {e}")))?;
        let pid = trusty_common::uds::peer_pid(stream)
            .ok_or_else(|| BindingError::Identity("no server peer pid".into()))?;
        let exe = self.procs.executable(pid).map_err(|_| {
            BindingError::Identity(format!("server pid {pid}: executable unreadable"))
        })?;
        if !self.tm_exes.contains(&canonical(&exe)) {
            return Err(BindingError::Identity(format!(
                "server pid {pid} runs {}, not a tm executable",
                exe.display()
            )));
        }
        let start_time_us = self
            .procs
            .start_unix_micros(pid)
            .map_err(|_| BindingError::Identity(format!("server pid {pid}: start unreadable")))?;
        self.note_server(ChainLink { pid, start_time_us });
        Ok(())
    }

    /// Record the proven server; a change from the last one is logged and
    /// marks every later answer `rebound`.
    ///
    /// Test: `tm_identity_change_marks_later_bindings_rebound`.
    pub(crate) fn note_server(&self, now: ChainLink) {
        let mut server = self.server.lock();
        if let Some(before) = *server
            && before != now
        {
            tracing::warn!(
                before_pid = before.pid,
                before_start_us = before.start_time_us,
                pid = now.pid,
                start_us = now.start_time_us,
                "scope: tm daemon identity changed; later bindings are marked rebound"
            );
            self.rebound.store(true, Ordering::SeqCst);
        }
        *server = Some(now);
    }

    /// Whether the tm daemon's identity has changed since the first answer.
    pub(crate) fn is_rebound(&self) -> bool {
        self.rebound.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl BindingSource for TmBindingSource {
    async fn binding_lookup(&self, chain: &[ChainLink]) -> Result<BindingAnswer, BindingError> {
        let mut answer: BindingAnswer = self
            .call(METHOD_BINDING_LOOKUP, json!({ "chain": chain }))
            .await?;
        answer.rebound = self.is_rebound();
        Ok(answer)
    }

    async fn grant_check(
        &self,
        session_id: &str,
        palace_id: &str,
        verb: Access,
    ) -> Result<GrantAnswer, BindingError> {
        let params = json!({ "session_id": session_id, "palace_id": palace_id, "verb": verb });
        self.call(METHOD_GRANT_CHECK, params).await
    }
}
