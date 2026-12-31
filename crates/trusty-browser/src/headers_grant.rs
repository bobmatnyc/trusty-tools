//! The vault chain of the extra request headers (#14102).
//!
//! Why: a header value is a secret, so an agent names it by reference and
//! never holds it. The secrets server judges agent denies on the ancestry of
//! the process that asks for a grant, and the broker has no agent ancestor: a
//! grant the broker minted itself would open denied keys.
//! What: two halves in two processes. The MCP process, which runs under the
//! agent, mints one one-shot grant per header with [`Grantor::mint`], naming
//! the broker ([`broker_pid`]) as the only process that may read and the site
//! the value is for, and passes the [`Token`] over `agent.sock`. The broker reads the value with
//! [`Vault::resolve`], naming its own checked site. The secrets server refuses
//! a site the user did not list for the key, and a grant made for another site
//! or for none. The broker half has no way to mint. Every failure is a
//! [`VaultFault`], which carries no input, no path and no server text.
//! Test: `headers_grant_tests.rs`, against an in-process secrets server over
//! an in-memory backend, and against a fake socket server.

use std::fmt;
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};

use trusty_secrets::api::methods::{
    ExecGrantRequest, ExecGrantResponse, RevokeRequest, RevokeResponse, method,
};
use trusty_secrets::granted::{GrantedClient, GrantedError};
use trusty_secrets::server::{ClientError, ErrorKind, OnDemandSecrets, PROJECT_FIELD};
use trusty_secrets::{SecretKey, SecretRef, SecretValue, SiteOrigin};

use crate::peer::verify_peer;

/// Grant lifetime: four resolves in a row, each at the client's own bound.
///
/// The MCP side revokes its grants once the broker answers, so this only
/// bounds a grant whose MCP process died.
/// Test: `a_grant_outlasts_four_slow_reads`.
pub(crate) const GRANT_TTL_S: u64 = 600;
/// A grant token is 64 lowercase hex digits.
const TOKEN_LEN: usize = 64;

/// Why a header value was not read. Every variant refuses the whole call.
///
/// Why: a refusal must not repeat what the caller sent, which may be a
/// literal secret, nor what the secrets server said. What: fixed tokens only;
/// the type is `Copy`, so it can hold no text.
/// Test: `a_literal_or_malformed_reference_is_refused_without_echo`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum VaultFault {
    /// Not a well-formed `secret://KEY`; a literal value lands here.
    #[error("not_a_vault_reference")]
    NotAReference,
    /// `secret://<owner>/KEY` or `secret://<owner>/<repo>/KEY`.
    #[error("pinned_reference_unsupported")]
    PinnedReference,
    /// The owner denied this key to agents.
    #[error("key_denied")]
    KeyDenied,
    /// The project's vaults hold no such key.
    #[error("key_not_found")]
    KeyNotFound,
    /// The grant is unknown, spent, expired or names another process.
    #[error("grant_refused")]
    GrantRefused,
    /// The token is not a grant token.
    #[error("grant_malformed")]
    MalformedToken,
    /// The process behind `agent.sock` could not be identified.
    #[error("broker_unverified")]
    BrokerUnverified,
    /// The user has not listed the site for this key.
    #[error("site_not_listed")]
    SiteNotListed,
    /// The secrets service is older than its site check, and refused the call.
    #[error("secrets_service_too_old")]
    ServiceTooOld,
    /// The secrets service did not answer, or failed.
    #[error("vault_unavailable")]
    Unavailable,
}

/// The key a `secret://KEY` reference names.
///
/// Why: a literal value is refused before anything is sent (criterion 3). A
/// grant carries a key and no vault, so the server would answer a pinned
/// reference from the project's own lookup order, which may be another vault.
/// What: `SecretRef::parse`, accepting the unscoped form only.
/// Test: `a_literal_or_malformed_reference_is_refused_without_echo`,
/// `a_pinned_reference_is_refused`.
pub(crate) fn reference(raw: &str) -> Result<SecretKey, VaultFault> {
    match SecretRef::parse(raw) {
        Ok(SecretRef::Unscoped { key }) => Ok(key),
        Ok(_) => Err(VaultFault::PinnedReference),
        Err(_) => Err(VaultFault::NotAReference),
    }
}

/// A one-shot grant token; `Debug` redacts it.
///
/// Test: `a_token_is_checked_and_never_shown`.
#[derive(Clone)]
pub(crate) struct Token(String);

impl Token {
    /// A token as received; anything but 64 lowercase hex digits is refused.
    pub(crate) fn parse(raw: &str) -> Result<Token, VaultFault> {
        let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
        if raw.len() == TOKEN_LEN && raw.bytes().all(hex) {
            Ok(Token(raw.to_owned()))
        } else {
            Err(VaultFault::MalformedToken)
        }
    }

    /// The token text, for the `agent.sock` frame and the token file only.
    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(<redacted>)")
    }
}

/// The pid of the process serving the `agent.sock` connection `sock`.
///
/// Why: the grant names the one process that may read, and that must come
/// from the kernel, never from a frame. What: refuses a peer of another user,
/// then reads `LOCAL_PEERPID` on macOS or `SO_PEERCRED` on Linux. A failed
/// read, an unusable pid or another platform is `BrokerUnverified`.
/// Test: `the_broker_pid_is_the_kernels`, `an_unreadable_peer_is_refused`.
pub(crate) fn broker_pid(sock: &impl AsRawFd) -> Result<u32, VaultFault> {
    pid_of(sock, |s| verify_peer(s).is_ok())
}

/// [`broker_pid`] with the owner check as a parameter: a test cannot make a
/// peer of another user. Test: `a_real_peer_of_another_user_is_refused`.
fn pid_of<S: AsRawFd>(sock: &S, same_user: impl Fn(&S) -> bool) -> Result<u32, VaultFault> {
    reader_pid(same_user(sock), peer_pid(sock))
}

/// The pid a grant may name: a proven same-user peer, a read that worked, and
/// a real process. Test: `each_doubt_about_the_peer_refuses`.
fn reader_pid(same_user: bool, pid: io::Result<libc::pid_t>) -> Result<u32, VaultFault> {
    if !same_user {
        return Err(VaultFault::BrokerUnverified);
    }
    let pid = pid.map_err(|_| VaultFault::BrokerUnverified)?;
    match u32::try_from(pid) {
        Ok(pid) if pid > 1 => Ok(pid),
        _ => Err(VaultFault::BrokerUnverified),
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn peer_pid(sock: &impl AsRawFd) -> io::Result<libc::pid_t> {
    crate::peer_darwin::kernel_pid(sock)
}

#[cfg(target_os = "linux")]
pub(crate) fn peer_pid(sock: &impl AsRawFd) -> io::Result<libc::pid_t> {
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    peer_option(sock, libc::SOL_SOCKET, libc::SO_PEERCRED, &mut cred)?;
    Ok(cred.pid)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn peer_pid(_sock: &impl AsRawFd) -> io::Result<libc::pid_t> {
    Err(io::ErrorKind::Unsupported.into())
}

/// `getsockopt` into `out`; an answer of another size is an error.
/// Test: `an_answer_of_another_size_is_refused`.
#[cfg(target_os = "linux")]
fn peer_option<T: Copy>(
    sock: &impl AsRawFd,
    level: libc::c_int,
    name: libc::c_int,
    out: &mut T,
) -> io::Result<()> {
    let size = size_of::<T>() as libc::socklen_t;
    let mut len = size;
    // SAFETY: `out` is one writable plain-data `T` and `len` holds its size.
    let rc = unsafe {
        libc::getsockopt(
            sock.as_raw_fd(),
            level,
            name,
            (out as *mut T).cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    if len != size {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(())
}

/// The MCP half: mints and revokes grants as the agent's own process.
///
/// Test: `an_agents_open_key_resolves_once_in_the_broker`.
#[derive(Debug)]
pub(crate) struct Grantor {
    client: OnDemandSecrets,
    project: PathBuf,
}

impl Grantor {
    /// A grantor for keys in the scopes of the checkout at `project`.
    pub(crate) fn new(client: OnDemandSecrets, project: PathBuf) -> Grantor {
        Grantor { client, project }
    }

    /// One one-shot grant per key, in order, for `origin` only, readable only
    /// by `broker`; or the key refused and why.
    ///
    /// Why: this process is the registrar, so the server judges the agent's
    /// own ancestry and refuses a denied key, or one whose list lacks `origin`,
    /// here, before the broker hears of the call or any value is read. What: one `secrets.grant` per key, since a one-shot grant is
    /// spent by its first read. The first failure revokes the grants already
    /// minted and refuses all of them.
    /// Test: `a_denied_key_is_refused_before_the_broker_is_asked`,
    /// `a_missing_key_is_refused`, `a_failed_mint_revokes_the_earlier_grants`,
    /// `an_unlisted_site_is_refused_before_the_broker_is_asked`.
    pub(crate) async fn mint(
        &self,
        broker: u32,
        keys: &[SecretKey],
        origin: &SiteOrigin,
    ) -> Result<Vec<Token>, (SecretKey, VaultFault)> {
        let mut tokens = Vec::with_capacity(keys.len());
        for key in keys {
            match self.mint_one(broker, key, origin).await {
                Ok(token) => tokens.push(token),
                Err(fault) => {
                    self.revoke(&tokens).await;
                    return Err((key.clone(), fault));
                }
            }
        }
        Ok(tokens)
    }

    async fn mint_one(
        &self,
        broker: u32,
        key: &SecretKey,
        origin: &SiteOrigin,
    ) -> Result<Token, VaultFault> {
        let project = self.project.to_str().ok_or(VaultFault::Unavailable)?;
        let request = ExecGrantRequest::new(broker, [key.clone()], GRANT_TTL_S)
            .one_shot()
            .for_destination(origin.clone());
        let mut params = serde_json::to_value(&request).map_err(|_| VaultFault::Unavailable)?;
        params[PROJECT_FIELD] = project.into();
        let reply = self
            .client
            .call(method::GRANT, params)
            .await
            .map_err(|e| client_fault(&e))?;
        let granted: ExecGrantResponse =
            serde_json::from_value(reply).map_err(|_| VaultFault::Unavailable)?;
        Token::parse(&granted.token)
    }

    /// Remove `tokens`' grants, once the broker has answered.
    ///
    /// Best effort: a grant is one-shot, expires, and opens only for the
    /// broker's pid. Test: `a_failed_mint_revokes_the_earlier_grants`.
    pub(crate) async fn revoke(&self, tokens: &[Token]) {
        for token in tokens {
            if let Ok(params) = serde_json::to_value(RevokeRequest::new(token.expose())) {
                let gone = self.client.call(method::REVOKE, params).await;
                let _ = gone.map(serde_json::from_value::<RevokeResponse>);
            }
        }
    }
}

/// The fault of a failed grant call; the server's text is dropped.
fn client_fault(error: &ClientError) -> VaultFault {
    match error {
        ClientError::Rpc(failure) => failure
            .kind
            .map_or(VaultFault::Unavailable, |k| kind_fault(k.as_str())),
        _ => VaultFault::Unavailable,
    }
}

/// A server error kind as a fault; an unknown one is `Unavailable`.
///
/// Every request here names a site and is otherwise well formed, so
/// `invalid_params` can only come from a server that does not know the field.
/// Test: `a_denied_key_is_refused_before_the_broker_is_asked`,
/// `an_older_secrets_service_is_named`,
/// `a_missing_key_is_refused`, `a_grant_opens_for_the_named_process_only`.
fn kind_fault(kind: &str) -> VaultFault {
    let is = |k: ErrorKind| k.as_str() == kind;
    if is(ErrorKind::AgentKeyDenied) || is(ErrorKind::AgentUseRefused) {
        VaultFault::KeyDenied
    } else if is(ErrorKind::NotFound) {
        VaultFault::KeyNotFound
    } else if is(ErrorKind::GrantRefused) {
        VaultFault::GrantRefused
    } else if is(ErrorKind::SiteNotListed) {
        VaultFault::SiteNotListed
    } else if is(ErrorKind::InvalidParams) {
        VaultFault::ServiceTooOld
    } else {
        VaultFault::Unavailable
    }
}

/// Reads one value under one token; the seam the header tests fake.
pub(crate) trait Resolve {
    /// The value of `key` for a request to `origin`, or why there is none. Blocking.
    fn resolve(
        &self,
        key: &SecretKey,
        origin: &SiteOrigin,
        token: &Token,
    ) -> Result<SecretValue, VaultFault>;
}

/// The broker half: reads a value with a token it was handed.
///
/// Why: the broker must read and never grant, so this holds only the
/// resolve-only client. What: every read is a `resolve_for`; a plain `resolve`
/// names no site, so the server would check none, and it is never used. `dir`
/// is the broker's private state directory, where the token file is made;
/// `socket` replaces the home directory's secrets socket.
/// Test: `an_agents_open_key_resolves_once_in_the_broker`,
/// `the_broker_half_sends_only_a_resolve`,
/// `a_grant_for_no_site_or_another_opens_nothing`.
#[derive(Debug)]
pub(crate) struct Vault {
    pub(crate) dir: PathBuf,
    pub(crate) socket: Option<PathBuf>,
}

impl Resolve for Vault {
    fn resolve(
        &self,
        key: &SecretKey,
        origin: &SiteOrigin,
        token: &Token,
    ) -> Result<SecretValue, VaultFault> {
        let fd = token_file(&self.dir, token).map_err(|_| VaultFault::Unavailable)?;
        let mut client = GrantedClient::from_token_fd(fd).map_err(|e| granted_fault(&e))?;
        if let Some(socket) = &self.socket {
            client = client.with_socket(socket);
        }
        client
            .resolve_for(key, origin)
            .map_err(|e| granted_fault(&e))
    }
}

/// The read-only descriptor of a nameless file holding `token`.
///
/// Why: `GrantedClient` takes a token only from an unlinked read-only file.
/// Test: `the_token_file_never_has_a_name_while_it_holds_a_token`.
fn token_file(dir: &Path, token: &Token) -> io::Result<OwnedFd> {
    let (read, mut write) = unnamed_file(dir)?;
    write.write_all(token.expose().as_bytes())?;
    Ok(read.into())
}

/// The read and write handles of one empty owner-only file with no name left.
///
/// Why: its name is gone before the caller can write, so no named file ever
/// holds the token. Test: `the_file_has_no_name_before_the_token_is_written`.
fn unnamed_file(dir: &Path) -> io::Result<(File, File)> {
    let named = tempfile::Builder::new()
        .prefix(".header-grant-")
        .tempfile_in(dir)?;
    let read = File::open(named.path())?;
    let (write, path) = named.into_parts();
    path.close()?;
    Ok((read, write))
}

/// The fault of a failed read; paths and the server's text are dropped.
fn granted_fault(error: &GrantedError) -> VaultFault {
    match error {
        GrantedError::Refused(refusal) => refusal
            .kind
            .as_deref()
            .map_or(VaultFault::Unavailable, kind_fault),
        GrantedError::InvalidToken => VaultFault::MalformedToken,
        _ => VaultFault::Unavailable,
    }
}

#[cfg(test)]
#[path = "headers_grant_tests.rs"]
mod tests;
