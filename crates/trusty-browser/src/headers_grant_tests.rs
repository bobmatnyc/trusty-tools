//! The vault chain (#14102) against an in-process secrets server.
//!
//! No test touches the Keychain, the user's vault or its service: the server
//! serves a temp-dir socket over a `MemoryBackend`, its index and config sit
//! in the same temp dir, and the client's spawn program does not exist. Every
//! value is invented.

use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::oneshot;
use trusty_secrets::server::{
    BackendFactory, ServerSettings, serve_with_agent_callers, serve_without_agent_callers,
};
use trusty_secrets::store::{ControlItem, MemoryBackend, SecretBackend};
use trusty_secrets::{BackendId, SecretsError, VaultName};

use super::*;

/// The invented value; no output may hold it.
const CANARY: &str = "CANARY-14102-vault-c0ffee";
const VAULT: &str = "trusty/acme/web";

fn key(name: &str) -> SecretKey {
    SecretKey::new(name).expect("key")
}

struct Harness {
    tmp: TempDir,
    backend: Arc<MemoryBackend>,
    grantor: Grantor,
    vault: Vault,
    _stop: oneshot::Sender<()>,
}

fn client_at(tmp: &Path, socket: &Path) -> OnDemandSecrets {
    OnDemandSecrets::at(socket).with_program(tmp.join("no-such-program"))
}

fn git(repo: &Path, args: &[&str]) {
    let ran = Command::new("git").arg("-C").arg(repo).args(args).status();
    assert!(ran.expect("git runs").success());
}

/// A served memory vault holding `OPEN_KEY`; every caller is an agent or none is.
async fn harness(agent: bool) -> Harness {
    let tmp = TempDir::new().expect("tempdir");
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).expect("mkdir");
    git(&repo, &["init", "-q"]);
    let origin = "https://github.com/Acme/Web.git";
    git(&repo, &["remote", "add", "origin", origin]);
    let settings = ServerSettings::new(
        tmp.path().join("run").join("s.sock"),
        tmp.path().join("index"),
        tmp.path().join("machine.yaml"),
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
    let socket = settings.socket.clone();
    let (stop, stopped) = oneshot::channel::<()>();
    let done = async move {
        let _ = stopped.await;
    };
    if agent {
        tokio::spawn(serve_with_agent_callers(settings, backends, done));
    } else {
        tokio::spawn(serve_without_agent_callers(settings, backends, done));
    }
    for _ in 0..500 {
        if UnixStream::connect(&socket).is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let grantor = Grantor::new(client_at(tmp.path(), &socket), repo);
    let vault = Vault {
        dir: tmp.path().to_path_buf(),
        socket: Some(socket),
    };
    let h = Harness {
        tmp,
        backend,
        grantor,
        vault,
        _stop: stop,
    };
    h.store("OPEN_KEY").await;
    h
}

impl Harness {
    async fn store(&self, name: &str) {
        let params = json!({"project": self.grantor.project, "vault": VAULT,
            "key": name, "value": CANARY});
        self.grantor
            .client
            .call(method::SET, params)
            .await
            .expect("set");
    }

    fn deny(&self, name: &str) {
        let vault = VaultName::new(VAULT).expect("vault");
        self.backend
            .set_control_item(ControlItem::AgentDeny, &vault, Some(&key(name)), true)
            .expect("deny");
    }

    /// The broker's read, off the runtime as the broker runs it.
    async fn read(&self, name: &str, token: &Token) -> Result<SecretValue, VaultFault> {
        let vault = Vault {
            dir: self.vault.dir.clone(),
            socket: self.vault.socket.clone(),
        };
        let (key, token) = (key(name), token.clone());
        tokio::task::spawn_blocking(move || vault.resolve(&key, &token))
            .await
            .expect("join")
    }
}

/// No file under `dir` holds `text`.
fn assert_not_on_disk(dir: &Path, text: &str) {
    for entry in std::fs::read_dir(dir).expect("dir") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            assert_not_on_disk(&path, text);
        } else if path.is_file() {
            let bytes = std::fs::read(&path).expect("read");
            let held = bytes.windows(text.len()).any(|w| w == text.as_bytes());
            assert!(!held, "{} holds it", path.display());
        }
    }
}

#[test]
fn a_literal_or_malformed_reference_is_refused_without_echo() {
    for raw in [
        CANARY,
        "",
        "secret:/OPEN_KEY",
        "SECRET://OPEN_KEY",
        " secret://OPEN_KEY",
        "secret://",
        "secret:///OPEN_KEY",
        "secret://OPEN_KEY\r\nX: 1",
        "secret://CANARY-14102 with spaces",
        "secret://a/b/c/CANARY-14102",
    ] {
        let fault = reference(raw).expect_err(raw);
        assert_eq!(fault, VaultFault::NotAReference, "{raw:?}");
        assert!(!format!("{fault} {fault:?}").contains("CANARY"));
    }
    assert_eq!(reference("secret://OPEN_KEY"), Ok(key("OPEN_KEY")));
}

/// A grant names no vault, so honouring only the key would read another one.
#[test]
fn a_pinned_reference_is_refused() {
    for raw in ["secret://acme/OPEN_KEY", "secret://acme/web/OPEN_KEY"] {
        assert_eq!(reference(raw), Err(VaultFault::PinnedReference));
    }
}

#[test]
fn a_token_is_checked_and_never_shown() {
    let good = "0f".repeat(32);
    let token = Token::parse(&good).expect("token");
    assert_eq!(token.expose(), good);
    assert!(!format!("{token:?}").contains("0f"));
    for bad in [
        "",
        CANARY,
        &good[1..],
        &good.to_uppercase(),
        &format!("{good}0"),
    ] {
        let fault = Token::parse(bad).expect_err("malformed");
        assert_eq!(fault, VaultFault::MalformedToken);
    }
}

#[test]
fn the_broker_pid_is_the_kernels() {
    let (a, _b) = UnixStream::pair().expect("pair");
    assert_eq!(broker_pid(&a), Ok(std::process::id()));
}

#[test]
fn an_unreadable_peer_is_refused() {
    let file = tempfile::tempfile().expect("file");
    assert_eq!(broker_pid(&file), Err(VaultFault::BrokerUnverified));
}

#[test]
fn a_real_peer_of_another_user_is_refused() {
    let (a, _b) = UnixStream::pair().expect("pair");
    assert_eq!(pid_of(&a, |_| true), Ok(std::process::id()));
    let refused = pid_of(&a, |_| false);
    assert_eq!(refused, Err(VaultFault::BrokerUnverified));
}

#[cfg(target_os = "linux")]
#[test]
fn an_answer_of_another_size_is_refused() {
    let (a, _b) = UnixStream::pair().expect("pair");
    // Room for more than the one `ucred` the kernel writes.
    let mut out = [0u32; 8];
    let read = peer_option(&a, libc::SOL_SOCKET, libc::SO_PEERCRED, &mut out);
    let kind = read.expect_err("short answer").kind();
    assert_eq!(kind, std::io::ErrorKind::InvalidData);
}

#[test]
fn the_file_has_no_name_before_the_token_is_written() {
    use std::os::unix::fs::MetadataExt;
    let dir = TempDir::new().expect("dir");
    let (_read, write) = unnamed_file(dir.path()).expect("file");
    let meta = write.metadata().expect("meta");
    assert_eq!((meta.nlink(), meta.len()), (0, 0));
}

#[test]
fn each_doubt_about_the_peer_refuses() {
    assert_eq!(reader_pid(true, Ok(4242)), Ok(4242));
    let unread = || Err(std::io::ErrorKind::InvalidData.into());
    for (same_user, pid) in [
        (false, Ok(4242)),
        (true, unread()),
        (true, Ok(-1)),
        (true, Ok(0)),
        (true, Ok(1)),
    ] {
        let refused = reader_pid(same_user, pid);
        assert_eq!(refused, Err(VaultFault::BrokerUnverified));
    }
}

#[test]
fn a_grant_outlasts_four_slow_reads() {
    assert!(GRANT_TTL_S > 4 * trusty_secrets::granted::RESOLVE_WAIT.as_secs());
}

#[test]
fn the_token_file_never_has_a_name_while_it_holds_a_token() {
    let dir = TempDir::new().expect("dir");
    let token = Token::parse(&"ab".repeat(32)).expect("token");
    let _fd = token_file(dir.path(), &token).expect("file");
    assert_eq!(std::fs::read_dir(dir.path()).expect("ls").count(), 0);
    let missing = dir.path().join("absent");
    assert!(token_file(&missing, &token).is_err());
    // The fault names neither the directory nor the token.
    let vault = Vault {
        dir: missing,
        socket: None,
    };
    let fault = vault.resolve(&key("OPEN_KEY"), &token).expect_err("no dir");
    assert_eq!(fault, VaultFault::Unavailable);
}

#[tokio::test]
async fn an_agents_open_key_resolves_once_in_the_broker() {
    let h = harness(true).await;
    let minted = h
        .grantor
        .mint(std::process::id(), &[key("OPEN_KEY")])
        .await
        .expect("mint");
    let value = h.read("OPEN_KEY", &minted[0]).await.expect("read");
    assert_eq!(value.expose(), CANARY);
    assert!(!format!("{value:?} {minted:?} {:?} {:?}", h.grantor, h.vault).contains(CANARY));
    // One shot: the same token opens nothing again.
    let again = h.read("OPEN_KEY", &minted[0]).await.expect_err("spent");
    assert_eq!(again, VaultFault::GrantRefused);
    // Neither the value nor the token was written anywhere, the audit included.
    assert_not_on_disk(h.tmp.path(), CANARY);
    assert_not_on_disk(h.tmp.path(), minted[0].expose());
}

#[tokio::test]
async fn a_denied_key_is_refused_before_the_broker_is_asked() {
    let h = harness(true).await;
    h.store("DENIED_KEY").await;
    h.deny("DENIED_KEY");
    let keys = [key("OPEN_KEY"), key("DENIED_KEY")];
    let fault = h.grantor.mint(std::process::id(), &keys).await;
    assert_eq!(fault.expect_err("denied"), VaultFault::KeyDenied);
}

/// A deny written after the mint still stops the broker's read.
#[tokio::test]
async fn a_key_denied_after_the_mint_is_not_read() {
    let h = harness(true).await;
    let keys = [key("OPEN_KEY")];
    let minted = h.grantor.mint(std::process::id(), &keys).await;
    h.deny("OPEN_KEY");
    let read = h.read("OPEN_KEY", &minted.expect("mint")[0]).await;
    assert_eq!(read.expect_err("denied"), VaultFault::KeyDenied);
}

#[tokio::test]
async fn a_missing_key_is_refused() {
    let agent = harness(true).await;
    let absent = [key("ABSENT")];
    let fault = agent.grantor.mint(std::process::id(), &absent).await;
    assert_eq!(fault.expect_err("absent"), VaultFault::KeyNotFound);
    // A person's grant is minted unseen, so the broker's read refuses it.
    let person = harness(false).await;
    let minted = person
        .grantor
        .mint(std::process::id(), &absent)
        .await
        .expect("mint");
    let read = person.read("ABSENT", &minted[0]).await;
    assert_eq!(read.expect_err("absent"), VaultFault::KeyNotFound);
}

#[tokio::test]
async fn a_grant_opens_for_the_named_process_only() {
    let h = harness(true).await;
    let mut other = Command::new("sleep").arg("60").spawn().expect("sleep");
    let minted = h.grantor.mint(other.id(), &[key("OPEN_KEY")]).await;
    let read = h.read("OPEN_KEY", &minted.expect("mint")[0]).await;
    other.kill().expect("kill");
    other.wait().expect("wait");
    assert_eq!(read.expect_err("other pid"), VaultFault::GrantRefused);
}

/// A key outside the grant is refused, so a swapped name opens nothing.
#[tokio::test]
async fn a_token_opens_its_own_key_only() {
    let h = harness(true).await;
    h.store("OTHER_KEY").await;
    let keys = [key("OPEN_KEY")];
    let minted = h.grantor.mint(std::process::id(), &keys).await;
    let read = h.read("OTHER_KEY", &minted.expect("mint")[0]).await;
    assert_eq!(read.expect_err("other key"), VaultFault::GrantRefused);
}

#[tokio::test]
async fn a_silent_or_absent_service_is_unavailable() {
    let tmp = TempDir::new().expect("dir");
    let socket = tmp.path().join("absent.sock");
    let grantor = Grantor::new(client_at(tmp.path(), &socket), tmp.path().to_path_buf());
    let fault = grantor.mint(std::process::id(), &[key("OPEN_KEY")]).await;
    assert_eq!(fault.expect_err("absent"), VaultFault::Unavailable);
    let vault = Vault {
        dir: tmp.path().to_path_buf(),
        socket: Some(socket),
    };
    let token = Token::parse(&"ab".repeat(32)).expect("token");
    let fault = vault.resolve(&key("OPEN_KEY"), &token);
    assert_eq!(fault.expect_err("absent"), VaultFault::Unavailable);
}

/// The requests a fake server saw.
type Seen = Arc<Mutex<Vec<Value>>>;

/// A socket that answers each request with `answer(n, request)`.
fn fake(tmp: &Path, answer: fn(usize, &Value) -> Value) -> (PathBuf, Seen) {
    let dir = tmp.join("run");
    std::fs::create_dir(&dir).expect("mkdir");
    std::fs::set_permissions(&dir, PermissionsExt::from_mode(0o700)).expect("mode");
    let socket = dir.join("s.sock");
    let listener = UnixListener::bind(&socket).expect("bind");
    std::fs::set_permissions(&socket, PermissionsExt::from_mode(0o600)).expect("mode");
    let seen = Seen::default();
    let log = Arc::clone(&seen);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut line = String::new();
            let read = BufReader::new(&stream).read_line(&mut line);
            // A liveness probe connects and sends nothing.
            let Ok(request) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            assert!(read.is_ok());
            let mut log = log.lock().expect("log");
            let mut reply = answer(log.len(), &request);
            reply["jsonrpc"] = "2.0".into();
            reply["id"] = request["id"].clone();
            log.push(request);
            let _ = stream.write_all(format!("{reply}\n").as_bytes());
        }
    });
    (socket, seen)
}

fn granted() -> Value {
    json!({"result": {"token": "ab".repeat(32), "expires_at": 1, "ttl_secs": 1}})
}

#[tokio::test]
async fn a_failed_mint_revokes_the_earlier_grants() {
    let tmp = TempDir::new().expect("dir");
    let (socket, seen) = fake(tmp.path(), |n, _| match n {
        0 => granted(),
        1 => json!({"error": {"code": -1, "message": CANARY, "data": {"kind": "not_found"}}}),
        _ => json!({"result": {"revoked": true}}),
    });
    let grantor = Grantor::new(client_at(tmp.path(), &socket), tmp.path().to_path_buf());
    let fault = grantor
        .mint(4242, &[key("A"), key("B"), key("C")])
        .await
        .expect_err("second");
    assert_eq!(fault, VaultFault::KeyNotFound);
    assert!(!format!("{fault} {fault:?}").contains("CANARY"));
    let seen = seen.lock().expect("seen");
    let methods: Vec<_> = seen.iter().map(|r| r["method"].clone()).collect();
    assert_eq!(
        methods,
        ["secrets.grant", "secrets.grant", "secrets.revoke"]
    );
    assert_eq!(seen[2]["params"]["token"], "ab".repeat(32));
    let grant = &seen[0]["params"];
    assert_eq!(grant["child_pid"], 4242);
    assert_eq!(grant["one_shot"], true);
    assert_eq!(grant["keys"], json!(["A"]));
}

/// An answer that is not a grant token, or not an answer, mints nothing.
#[tokio::test]
async fn an_unusable_grant_answer_is_refused() {
    for (answer, want) in [
        (
            (|_, _| json!({"result": {"token": CANARY, "expires_at": 1, "ttl_secs": 1}}))
                as fn(usize, &Value) -> Value,
            VaultFault::MalformedToken,
        ),
        (|_, _| json!({"result": CANARY}), VaultFault::Unavailable),
        (|_, _| json!({}), VaultFault::Unavailable),
        (
            |_, _| json!({"error": {"code": 1, "message": CANARY}}),
            VaultFault::Unavailable,
        ),
    ] {
        let tmp = TempDir::new().expect("dir");
        let (socket, _) = fake(tmp.path(), answer);
        let grantor = Grantor::new(client_at(tmp.path(), &socket), tmp.path().to_path_buf());
        let fault = grantor.mint(4242, &[key("A")]).await.expect_err("bad");
        assert_eq!(fault, want);
    }
}

#[test]
fn the_broker_half_sends_only_a_resolve() {
    let tmp = TempDir::new().expect("dir");
    // The answer names another key: its value must not be used.
    let (socket, seen) = fake(
        tmp.path(),
        |_, _| json!({"result": {"key": "OTHER", "value": CANARY}}),
    );
    let vault = Vault {
        dir: tmp.path().to_path_buf(),
        socket: Some(socket),
    };
    let token = Token::parse(&"ab".repeat(32)).expect("token");
    let fault = vault.resolve(&key("OPEN_KEY"), &token).expect_err("other");
    assert_eq!(fault, VaultFault::Unavailable);
    assert!(!format!("{fault} {fault:?}").contains("CANARY"));
    let seen = seen.lock().expect("seen");
    let methods: Vec<_> = seen.iter().map(|r| r["method"].clone()).collect();
    assert_eq!(methods, ["secrets.resolve"]);
}
