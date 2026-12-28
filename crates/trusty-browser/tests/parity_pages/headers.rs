//! `page_headers` through the broker, with a real secrets server in process
//! and a scripted extension worker (#14102). Every value is invented.
//!
//! The last test drives the `trusty-browser-mcp` binary, so it covers the
//! whole chain from the tool call to the worker's command.

use std::process::Stdio;

use tokio::io::{AsyncBufReadExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

use tokio::net::UnixListener;
use trusty_browser::proof::{Hello, Role, pairing_proof};

use super::secrets::Secrets;
use super::*;

#[path = "headers_live.rs"]
mod live;
#[path = "headers_takeover.rs"]
mod takeover;

/// A value no redaction rule knows by its shape, so only its own mask hides it.
const CANARY: &str = "plain canary one";
/// The pairing key of the capture's profile, as in `broker_grants.rs`.
const PAIRING_KEY: &str = "bc1755f18c664ce836300569acb31692fca2cbfa21aeb25edf99aa8127951418";
const SITE: &str = "https://app.example.test:8443";
const NAME: &str = "X-Preview-Identity";

struct Rig {
    dir: tempfile::TempDir,
    secrets: Secrets,
    broker: Broker,
    /// Session `a` holds [`A_LEASE`] on tab 7.
    a: UnixStream,
    worker: UnixStream,
    clock: Arc<Settable>,
}

async fn rig() -> Rig {
    rig_at(None).await
}

/// `socket` is a name beside the server's socket that the broker dials instead.
async fn rig_at(socket: Option<&str>) -> Rig {
    let dir = state_dir();
    let keys = [("OPEN_KEY", CANARY), ("SHUT_KEY", CANARY)];
    let secrets = Secrets::start(&keys).await;
    secrets.gate.list("OPEN_KEY", SITE);
    secrets.gate.list("SHUT_KEY", SITE);
    let clock = Arc::new(Settable::default());
    clock.set(5000.0);
    let options = options(dir.path(), Arc::clone(&clock) as Arc<dyn Monotonic>);
    let socket = socket.map_or_else(
        || secrets.socket(),
        |name| secrets.socket().with_file_name(name),
    );
    let broker = Broker::start_with_secrets(options, socket).expect("start");
    let mut conns = replay(dir.path(), Some("select-reply")).await;
    Rig {
        a: conns.remove("a").expect("a"),
        worker: conns.remove("worker").expect("worker"),
        dir,
        secrets,
        broker,
        clock,
    }
}

fn set_frame(value_ref: &str, grant: &str) -> String {
    format!(
        r#"{{"op":"page_headers","lease":"{A_LEASE}","origin":"{SITE}","headers":[{{"name":"{NAME}","value_ref":"{value_ref}","grant":"{grant}"}}]}}"#
    )
}

fn clear_frame() -> String {
    format!(r#"{{"op":"page_headers","lease":"{A_LEASE}","origin":null,"headers":[]}}"#)
}

/// The next command is a clear of `tab`; confirms it.
async fn expect_clear(worker: &mut UnixStream, tab: i64) {
    let cmd = answer(worker, r#"{"active":0}"#).await;
    let text = wire(&cmd);
    assert_eq!(cmd.get("op"), Some(&Json::from("page_headers")), "{text}");
    assert_eq!(cmd.get("tab"), Some(&Json::Int(tab)), "{text}");
    assert_eq!(cmd.get("origin"), Some(&Json::Null), "{text}");
    assert_eq!(cmd.get("headers"), Some(&Json::Array(Vec::new())), "{text}");
}

/// #12983: the banner's names follow the `select` of an agent that runs the binary.
async fn named(worker: &mut UnixStream) {
    let cmd = answer(worker, "true").await;
    assert_eq!(cmd.get("op"), Some(&Json::from("tab_mark")));
}

impl Rig {
    /// Ask for a set on `a` with a fresh grant; the worker has not answered yet.
    async fn ask(&mut self) -> Json {
        let grant = self.secrets.grant("OPEN_KEY", SITE).await;
        send_json(&mut self.a, &set_frame("secret://OPEN_KEY", &grant)).await;
        recv_json(&mut self.worker).await
    }

    /// Answer the command `cmd`: one header is in force.
    async fn confirm(&mut self, cmd: &Json) {
        let id = cmd.get("id").and_then(Json::as_str).expect("id");
        let email = cmd.get("email").and_then(Json::as_str).expect("email");
        let reply = format!(
            r#"{{"id":"{id}","ok":true,"email":"{email}","result":{{"active":1}},"tab":7}}"#
        );
        send_json(&mut self.worker, &reply).await;
    }

    /// Put one header in force on tab 7.
    async fn set(&mut self) -> Json {
        let cmd = self.ask().await;
        self.confirm(&cmd).await;
        let reply = recv_json(&mut self.a).await;
        assert_eq!(reply.get("ok"), Some(&Json::Bool(true)), "{}", wire(&reply));
        cmd
    }

    fn audit(&self) -> String {
        fs::read_to_string(self.dir.path().join("audit.jsonl")).expect("audit")
    }

    fn grant_of(&self, cmd: &Json) -> String {
        s(cmd, "grant").to_owned()
    }
}

/// Points 1, 3 and 5: the value reaches the worker's command and nothing else;
/// a repeat needs no `request_id` and runs again; an empty list clears.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_set_reaches_the_worker_once_and_leaves_no_trace() {
    let mut rig = rig().await;
    let before = rig.audit().lines().count();
    let mut tokens = Vec::new();
    for _ in 0..2 {
        let token = rig.secrets.grant("OPEN_KEY", SITE).await;
        send_json(&mut rig.a, &set_frame("secret://OPEN_KEY", &token)).await;
        let cmd = recv_json(&mut rig.worker).await;
        let want = format!(r#"[{{"name":"{NAME}","value":"{CANARY}"}}]"#);
        assert_eq!(cmd.get("headers").map(wire).as_deref(), Some(&*want));
        assert_eq!(cmd.get("origin"), Some(&Json::from(SITE)));
        assert_eq!(cmd.get("tab"), Some(&Json::Int(7)));
        assert!(!wire(&cmd).contains(&token), "the vault grant stays here");
        rig.confirm(&cmd).await;
        assert_eq!(
            wire(&recv_json(&mut rig.a).await),
            format!(r#"{{"ok":true,"tab":7,"origin":"{SITE}","headers":["{NAME}"]}}"#)
        );
        tokens.push(token);
    }
    send_json(&mut rig.a, &clear_frame()).await;
    expect_clear(&mut rig.worker, 7).await;
    assert_eq!(
        wire(&recv_json(&mut rig.a).await),
        r#"{"ok":true,"tab":7,"origin":null,"headers":[]}"#
    );

    let audit = rig.audit();
    let lines: Vec<Json> = audit
        .lines()
        .skip(before)
        .map(|l| Json::parse(l.as_bytes()).expect("json"))
        .collect();
    assert_eq!(lines.len(), 6, "{audit}");
    for (line, outcome) in lines.iter().zip(["admitted", "ok", "admitted", "ok"]) {
        assert_eq!(line.get("op"), Some(&Json::from("page_headers")));
        assert_eq!(line.get("outcome"), Some(&Json::from(outcome)));
        assert_eq!(line.get("origin"), Some(&Json::from(SITE)));
        let names = format!(r#"["{NAME}"]"#);
        assert_eq!(line.get("headers").map(wire), Some(names));
        let Json::Object(pairs) = line else {
            panic!("a line is an object");
        };
        let known = [
            "ts", "event", "grant", "scope", "profile", "op", "tab", "outcome", "origin", "headers",
        ];
        let extra = pairs.iter().find(|(k, _)| !known.contains(&k.as_str()));
        assert_eq!(extra, None, "the audit line holds more than it may");
    }
    tokens.extend([CANARY.to_owned(), "secret://".into(), "OPEN_KEY".into()]);
    for secret in &tokens {
        assert!(!audit.contains(secret), "{secret} in the audit log");
    }
    rig.broker.close().await;
}

/// Point 1: every refusal comes before the worker hears anything, with its
/// fixed reason and without the input.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_set_never_reaches_the_worker() {
    let mut rig = rig().await;
    let open = rig.secrets.grant("OPEN_KEY", SITE).await;
    let shut = rig.secrets.grant("SHUT_KEY", SITE).await;
    // Denied after its grant was made: the server judges the deny at the read.
    rig.secrets.deny("SHUT_KEY");
    // Grants for no site and for another one, both valid where they belong.
    const OTHER: &str = "https://www.example.com";
    rig.secrets.gate.list("OPEN_KEY", OTHER);
    let siteless = rig.secrets.siteless("OPEN_KEY").await;
    let astray = rig.secrets.grant("OPEN_KEY", OTHER).await;
    let spent = "0f".repeat(32);
    let good = "secret://OPEN_KEY";
    let host = set_frame(good, &open).replace(NAME, "Host");
    let elsewhere = set_frame(good, &open).replace(SITE, "https://app.example.test/p");
    let cases = [
        (
            set_frame(CANARY, &open),
            "InvalidRequest",
            "not_a_vault_reference",
        ),
        (set_frame(good, CANARY), "SecretRefused", "grant_malformed"),
        (set_frame(good, &spent), "SecretRefused", "grant_refused"),
        (set_frame(good, &siteless), "SecretRefused", "grant_refused"),
        (set_frame(good, &astray), "SecretRefused", "grant_refused"),
        (
            set_frame("secret://SHUT_KEY", &shut),
            "SecretRefused",
            "key_denied",
        ),
        (host, "InvalidRequest", "name_forbidden"),
        (elsewhere, "InvalidRequest", "origin_not_exact"),
    ];
    for (frame, code, reason) in cases {
        send_json(&mut rig.a, &frame).await;
        let reply = recv_json(&mut rig.a).await;
        let text = wire(&reply);
        assert_eq!(reply.get("error"), Some(&Json::from(code)), "{text}");
        assert_eq!(reply.get("reason"), Some(&Json::from(reason)), "{text}");
        for secret in [CANARY, &open, &shut, "secret://"] {
            assert!(!text.contains(secret), "{text}");
        }
    }
    let stale = set_frame(good, &open).replace(A_LEASE, "another-lease");
    send_json(&mut rig.a, &stale).await;
    let reply = recv_json(&mut rig.a).await;
    assert_eq!(reply.get("error"), Some(&Json::from("StaleLease")));
    // The refused lease came first: the grant was not spent.
    assert!(rig.secrets.read("OPEN_KEY", SITE, &open).await.is_ok());
    worker_quiet(&mut rig.worker, "a refused set reached the worker").await;
    let audit = rig.audit();
    for secret in [CANARY, &open, &shut, "secret://"] {
        assert!(!audit.contains(secret), "{secret} in the audit log");
    }
    rig.broker.close().await;
}

/// A site that leaves the list while its header is in force: the next set is
/// refused at the broker's read with its own reason, the worker hears nothing,
/// and the header already on the tab ends as it would have.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unlisted_site_at_the_read_is_refused_and_audited() {
    let mut rig = rig().await;
    rig.set().await;
    let shut = rig.secrets.grant("SHUT_KEY", SITE).await;
    let open = rig.secrets.grant("OPEN_KEY", SITE).await;
    rig.secrets.gate.unlist("OPEN_KEY", SITE);
    rig.secrets.gate.seen.lock().expect("seen").clear();
    // `SHUT_KEY` is still listed and read first, so one value was in hand.
    let two = set_frame("secret://OPEN_KEY", &open).replace(
        r#""headers":["#,
        &format!(
            r#""headers":[{{"name":"X-B","value_ref":"secret://SHUT_KEY","grant":"{shut}"}},"#
        ),
    );
    send_json(&mut rig.a, &two).await;
    let reply = recv_json(&mut rig.a).await;
    let text = wire(&reply);
    for (field, want) in [
        ("error", "SecretRefused"),
        ("reason", "site_not_listed"),
        ("key", "OPEN_KEY"),
        ("origin", SITE),
    ] {
        assert_eq!(reply.get(field), Some(&Json::from(want)), "{text}");
    }
    assert!(s(&reply, "next").contains("secrets.header_sites"), "{text}");
    for secret in [CANARY, &open, &shut, "secret://"] {
        assert!(!text.contains(secret), "{text}");
    }
    {
        // Every read named the site of the rule, and none was tried without it.
        let seen = rig.secrets.gate.seen.lock().expect("seen");
        assert_eq!(seen.len(), 2, "{seen:?}");
        assert!(
            seen.iter()
                .all(|(m, to)| m == "secrets.resolve" && to == SITE)
        );
    }
    worker_quiet(&mut rig.worker, "a refused set changed the older one").await;
    let line = last_audit(rig.dir.path());
    assert_eq!(line.get("outcome"), Some(&Json::from("SecretRefused")));
    assert_eq!(line.get("reason"), Some(&Json::from("site_not_listed")));
    assert_eq!(line.get("origin"), Some(&Json::from(SITE)));
    let audit = rig.audit();
    for secret in [CANARY, &open, &shut, "secret://", "OPEN_KEY"] {
        assert!(!audit.contains(secret), "{secret} in the audit log");
    }
    // The header set before is still in force: the session's end clears it.
    drop(rig.a);
    expect_clear(&mut rig.worker, 7).await;
    rig.broker.close().await;
}

/// Point 2: a released or expired lease ends nothing; the session's end does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_end_clears_its_headers_and_a_lease_end_does_not() {
    let mut rig = rig().await;
    let _other = attach(rig.dir.path()).await;
    rig.set().await;
    rig.clock.set(5000.0 + 3600.0);
    let read = format!(r#"{{"op":"page_read","lease":"{A_LEASE}"}}"#);
    send_json(&mut rig.a, &read).await;
    let reply = recv_json(&mut rig.a).await;
    assert_eq!(reply.get("error"), Some(&Json::from("StaleLease")));
    worker_quiet(&mut rig.worker, "an expired lease ended the headers").await;
    let lease = select(&mut rig.a, &mut rig.worker, 7).await;
    let release = format!(r#"{{"op":"release","lease":"{}"}}"#, s(&lease, "lease"));
    send_json(&mut rig.a, &release).await;
    recv_json(&mut rig.a).await;
    worker_quiet(&mut rig.worker, "a released lease ended the headers").await;
    drop(rig.a);
    expect_clear(&mut rig.worker, 7).await;
    rig.broker.close().await;
}

/// Point 2: the grant's end clears, whoever ends it. The clear and the
/// `grant_end` notice may come in either order.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_grant_end_clears_its_headers() {
    let mut rig = rig().await;
    let cmd = rig.set().await;
    let ident = rig.grant_of(&cmd);
    let core = Arc::clone(rig.broker.core());
    core.retire(&mut core.lock(), &ident, "revoked");
    let mut ops = Vec::new();
    for _ in 0..2 {
        let cmd = answer(&mut rig.worker, r#"{"active":0}"#).await;
        ops.push((s(&cmd, "op").to_owned(), cmd.get("headers").map(wire)));
    }
    ops.sort();
    let clear = ("page_headers".to_owned(), Some("[]".to_owned()));
    assert_eq!(ops, [("grant_end".to_owned(), None), clear]);
    rig.broker.close().await;
}

/// Point 2: a grant that ends while the worker installs the set still ends
/// it, and neither side waits for the other's lock.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_grant_that_ends_during_a_set_leaves_no_headers() {
    let mut rig = rig().await;
    let cmd = rig.ask().await;
    let ident = rig.grant_of(&cmd);
    let core = Arc::clone(rig.broker.core());
    core.retire(&mut core.lock(), &ident, "revoked");
    let end = answer(&mut rig.worker, r#""ended""#).await;
    assert_eq!(end.get("op"), Some(&Json::from("grant_end")));
    rig.confirm(&cmd).await;
    expect_clear(&mut rig.worker, 7).await;
    let reply = recv_json(&mut rig.a).await;
    assert_eq!(reply.get("error"), Some(&Json::from("GrantEnded")));
    rig.broker.close().await;
}

/// A slow vault or worker can outlast the lease; no other session may take the
/// tab before the set is done.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lease_is_in_use_while_its_set_runs() {
    let mut rig = rig().await;
    let mut other = attach(rig.dir.path()).await;
    let cmd = rig.ask().await;
    rig.clock.set(5000.0 + 3600.0);
    send_json(&mut other, r#"{"op":"select","tab":7}"#).await;
    let reply = recv_json(&mut other).await;
    assert_eq!(reply.get("error"), Some(&Json::from("TabClaimed")));
    rig.confirm(&cmd).await;
    let reply = recv_json(&mut rig.a).await;
    assert_eq!(reply.get("ok"), Some(&Json::Bool(true)), "{}", wire(&reply));
    rig.broker.close().await;
}

/// Point 2: an agent that dies while its set runs leaves no headers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_that_ends_during_a_set_leaves_no_headers() {
    let mut rig = rig().await;
    let cmd = rig.ask().await;
    let mut worker = rig.worker;
    drop(rig.a);
    let id = s(&cmd, "id");
    let email = s(&cmd, "email");
    let reply =
        format!(r#"{{"id":"{id}","ok":true,"email":"{email}","result":{{"active":1}},"tab":7}}"#);
    send_json(&mut worker, &reply).await;
    expect_clear(&mut worker, 7).await;
    rig.broker.close().await;
}

/// Point 2: a set with no answer may still be installed, so the connection
/// ends, which removes every rule; no clear is sent that could come too early.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unanswered_set_ends_the_connection() {
    let mut rig = rig().await;
    rig.ask().await;
    let reply = tokio::time::timeout(Duration::from_secs(20), async {
        let mut head = [0u8; 4];
        rig.a.read_exact(&mut head).await.expect("head");
        let mut body = vec![0u8; u32::from_ne_bytes(head) as usize];
        rig.a.read_exact(&mut body).await.expect("body");
        Json::parse(&body).expect("json")
    });
    let reply = reply.await.expect("an answer after the worker's bound");
    assert_eq!(
        wire(&reply),
        r#"{"ok":false,"error":"BrowserDisconnected"}"#
    );
    let mut rest = Vec::new();
    let closed = Duration::from_secs(5);
    let read = tokio::time::timeout(closed, rig.worker.read_to_end(&mut rest)).await;
    assert!(matches!(read, Ok(Ok(0))), "{read:?}: still connected");
    rig.broker.close().await;
}

/// Point 2: after a lost connection there is nobody to clear, and the grant,
/// which survives it, answers without the headers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lost_connection_ends_the_headers_and_keeps_the_session() {
    let mut rig = rig().await;
    rig.set().await;
    drop(rig.worker);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let grant = rig.secrets.grant("OPEN_KEY", SITE).await;
    send_json(&mut rig.a, &set_frame("secret://OPEN_KEY", &grant)).await;
    let reply = recv_json(&mut rig.a).await;
    assert_eq!(reply.get("ok"), Some(&Json::Bool(false)));
    assert!(
        rig.secrets.read("OPEN_KEY", SITE, &grant).await.is_ok(),
        "no value was read"
    );
    rig.broker.close().await;
}

/// Say hello as the capture's worker, back after a restart of its own.
async fn worker_back(state: &Path) -> UnixStream {
    let mut worker = UnixStream::connect(state.join("service.sock"))
        .await
        .expect("connect");
    let credential = format!("{{{}}}", credential());
    let enrolled = Json::parse(credential.as_bytes()).expect("credential");
    let hello = Hello {
        profile: "0dcdaf05-6de3-4872-9ad0-186105244c23",
        email: s(&enrolled, "email"),
        incarnation: "inc-1",
        nonce: &"d".repeat(64),
    };
    let frame = format!(
        r#"{{"type":"hello","profile":"{}","email":"{}","incarnation":"{}","nonce":"{}"}}"#,
        hello.profile, hello.email, hello.incarnation, hello.nonce
    );
    send_json(&mut worker, &frame).await;
    let challenge = recv_json(&mut worker).await;
    let nonce = s(&challenge, "nonce");
    let proof = pairing_proof(PAIRING_KEY, Role::Extension, &hello, nonce).expect("proof");
    send_json(
        &mut worker,
        &format!(r#"{{"type":"proof","proof":"{proof}"}}"#),
    )
    .await;
    let ack = recv_json(&mut worker).await;
    assert_eq!(ack.get("ok"), Some(&Json::Bool(true)), "{}", wire(&ack));
    worker
}

/// R2: a worker that stops while the vault is read ends neither the grant nor
/// the session, which goes on with the next worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_worker_lost_during_the_vault_read_keeps_the_session() {
    let mut rig = rig_at(Some("slow")).await;
    let path = rig.secrets.socket().with_file_name("slow");
    let slow = UnixListener::bind(&path).expect("bind");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("chmod");
    let grant = rig.secrets.grant("OPEN_KEY", SITE).await;
    send_json(&mut rig.a, &set_frame("secret://OPEN_KEY", &grant)).await;
    let asked = tokio::time::timeout(Duration::from_secs(10), slow.accept()).await;
    let (mut asked, _) = asked.expect("the broker reads the vault").expect("accept");

    drop(rig.worker);
    let core = Arc::clone(rig.broker.core());
    for _ in 0..500 {
        if core.lock().peers.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(core.lock().peers.is_empty(), "the worker is still there");

    let socket = rig.secrets.socket();
    tokio::spawn(async move {
        loop {
            let mut real = UnixStream::connect(&socket).await.expect("connect");
            let _ = tokio::io::copy_bidirectional(&mut asked, &mut real).await;
            asked = slow.accept().await.expect("accept").0;
        }
    });
    assert_eq!(
        wire(&recv_json(&mut rig.a).await),
        r#"{"ok":false,"error":"BrowserDisconnected"}"#
    );
    let spent = rig.secrets.read("OPEN_KEY", SITE, &grant).await;
    assert!(spent.is_err(), "the value was read before the refusal");

    let mut worker = worker_back(rig.dir.path()).await;
    let lease = select(&mut rig.a, &mut worker, 7).await;
    let grant = rig.secrets.grant("OPEN_KEY", SITE).await;
    let frame = set_frame("secret://OPEN_KEY", &grant).replace(A_LEASE, s(&lease, "lease"));
    send_json(&mut rig.a, &frame).await;
    let cmd = answer(&mut worker, r#"{"active":1}"#).await;
    assert_eq!(cmd.get("op"), Some(&Json::from("page_headers")));
    let reply = recv_json(&mut rig.a).await;
    assert_eq!(reply.get("ok"), Some(&Json::Bool(true)), "{}", wire(&reply));
    rig.broker.close().await;
}

/// Point 2: a tab another op finds gone loses its headers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tab_reported_gone_clears_its_headers() {
    let mut rig = rig().await;
    rig.set().await;
    let read = format!(r#"{{"op":"page_read","lease":"{A_LEASE}"}}"#);
    send_json(&mut rig.a, &read).await;
    refuse_next(&mut rig.worker, "TabNotFound", r#","tab":7"#).await;
    expect_clear(&mut rig.worker, 7).await;
    let reply = recv_json(&mut rig.a).await;
    assert_eq!(reply.get("error"), Some(&Json::from("TabNotFound")));
    rig.broker.close().await;
}

/// Point 4: the worker's codes reach the agent as they are, the lease holds,
/// and the broker clears whatever an older set left. Free text is dropped.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_worker_refusal_of_a_set_reaches_the_agent() {
    let mut rig = rig().await;
    let fields = format!(r#","tab":7,"cause":"{CANARY}""#);
    for code in ["HeadersUnsupported", "HeadersFailed", "DebuggerBusy"] {
        let grant = rig.secrets.grant("OPEN_KEY", SITE).await;
        send_json(&mut rig.a, &set_frame("secret://OPEN_KEY", &grant)).await;
        refuse_next(&mut rig.worker, code, &fields).await;
        expect_clear(&mut rig.worker, 7).await;
        assert_eq!(
            wire(&recv_json(&mut rig.a).await),
            format!(r#"{{"ok":false,"error":"{code}"}}"#)
        );
        assert_eq!(
            last_audit(rig.dir.path()).get("outcome"),
            Some(&Json::from(code))
        );
    }
    // An extension older than the op holds no rule and names the reload.
    let grant = rig.secrets.grant("OPEN_KEY", SITE).await;
    send_json(&mut rig.a, &set_frame("secret://OPEN_KEY", &grant)).await;
    refuse_next(&mut rig.worker, "InvalidOperation", "").await;
    refuse_next(&mut rig.worker, "InvalidOperation", "").await;
    let next = trusty_browser::refusal::RELOAD_NEXT;
    assert_eq!(
        wire(&recv_json(&mut rig.a).await),
        format!(r#"{{"ok":false,"error":"InvalidOperation","next":"{next}"}}"#)
    );
    rig.broker.close().await;
}

/// #12983: a set the user cancelled is refused with the reason and the step,
/// from the clear that follows it, and nothing of the worker's refusal itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_header_set_names_the_user() {
    let ours = "The user cancelled work on this tab. Ask the user before you act on it again";
    let named = r#"{"active":0,"user_cancelled":"ask first"}"#;
    for (cleared, next) in [(named, "ask first"), (r#"{"active":0}"#, ours)] {
        let mut rig = rig().await;
        let grant = rig.secrets.grant("OPEN_KEY", SITE).await;
        send_json(&mut rig.a, &set_frame("secret://OPEN_KEY", &grant)).await;
        let fields = format!(r#","tab":7,"next":"{CANARY}""#);
        refuse_next(&mut rig.worker, "UserCancelled", &fields).await;
        answer(&mut rig.worker, cleared).await;
        let reply = recv_json(&mut rig.a).await;
        let detail = |k: &str| reply.get(k).and_then(Json::as_str).map(str::to_owned);
        assert_eq!(detail("error").as_deref(), Some("UserCancelled"));
        assert_eq!(detail("reason").as_deref(), Some("user_cancelled"));
        assert_eq!(detail("next").as_deref(), Some(next), "{}", wire(&reply));
        assert_eq!(reply.get("tab"), Some(&Json::Int(7)));
        assert!(!rig.audit().contains(CANARY) && !wire(&reply).contains(CANARY));
        rig.broker.close().await;
    }
}

/// Point 6 (F6 guard 4): a header set before a capture is masked in its file,
/// although the worker sent it unmasked. Fails with an empty mask in place of
/// `core.headers.watch()` in `pages_netcap.rs`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_header_set_before_a_capture_is_masked_in_the_file() {
    let mut rig = rig().await;
    rig.set().await;
    let out = rig.dir.path().join("cap.jsonl");
    send_json(&mut rig.a, &net_request(&out, "")).await;
    let handle = "0123456789abcdef0123456789abcdef";
    let start = format!(r#"{{"capture":"{handle}","entries":1,"truncated":false}}"#);
    answer(&mut rig.worker, &start).await;
    let echo = format!(r#""X-Echo":"it was {CANARY}!""#);
    let entry = net_entry()
        .replace(
            r#""request_headers":{"#,
            &format!(r#""request_headers":{{"{NAME}":"{CANARY}","#),
        )
        .replace(
            r#""response_headers":{"#,
            &format!(r#""response_headers":{{{echo},"#),
        )
        .replace(
            r#""response_body":null"#,
            &format!(r#""response_body":"{{\"note\":\"{CANARY}\",\"kept\":\"word\"}}""#),
        );
    assert_eq!(entry.matches(CANARY).count(), 3);
    answer(
        &mut rig.worker,
        &format!(r#"{{"entries":[{entry}],"next":1}}"#),
    )
    .await;
    let reply = recv_json(&mut rig.a).await;
    assert_eq!(reply.get("ok"), Some(&Json::Bool(true)), "{}", wire(&reply));
    let file = fs::read_to_string(&out).expect("capture file");
    assert!(file.contains("X-Echo") && file.contains("kept"), "{file}");
    assert!(!file.contains(CANARY), "{file}");
    rig.broker.close().await;
}

/// The `trusty-browser-mcp` binary, run in the checkout under the test home.
struct Agent {
    _child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
}

/// The file under `home` that shows an [`Agent`] started a secrets server.
fn started(home: &Path) -> std::path::PathBuf {
    home.join("secrets-started")
}

impl Agent {
    /// Why: when the test's secrets server is gone, no installed one may take
    /// its place. What: the variable stops every start; should that fail, the
    /// first `trusty-secrets` on the `PATH` is a stand-in that only writes
    /// [`started`]. Test: `a_dead_secrets_server_is_never_replaced`.
    fn spawn(state: &Path, home: &Path, repo: &Path) -> Agent {
        let bin = home.join("bin");
        fs::create_dir_all(&bin).expect("mkdir");
        let stand_in = bin.join(trusty_secrets::server::SECRETS_SERVICE);
        let script = format!("#!/bin/sh\n: > '{}'\nexit 1\n", started(home).display());
        fs::write(&stand_in, script).expect("stand-in");
        fs::set_permissions(&stand_in, fs::Permissions::from_mode(0o755)).expect("chmod");
        let mut child = Command::new(env!("CARGO_BIN_EXE_trusty-browser-mcp"))
            .args(["--state", state.to_str().expect("utf-8")])
            .env("HOME", home)
            .env(trusty_secrets::server::SECRETS_EXTERNAL_ENV, "1")
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .current_dir(repo)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn trusty-browser-mcp");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = child.stdout.take().expect("stdout");
        Agent {
            _child: child,
            stdin,
            lines: BufReader::new(stdout).lines(),
        }
    }

    async fn ask(&mut self, tool: &str, args: &str) {
        let line = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{{\"name\":\"{tool}\",\"arguments\":{args}}}}}\n"
        );
        self.stdin.write_all(line.as_bytes()).await.expect("write");
    }

    /// The whole reply line.
    async fn hear(&mut self) -> String {
        let line = tokio::time::timeout(Duration::from_secs(20), self.lines.next_line());
        line.await.expect("in time").expect("read").expect("a line")
    }
}

/// Points 1 to 3: the tool call alone puts the vault's value in the worker's
/// command; the reply names the header only; the process's end clears it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_mcp_tool_sets_and_clears_headers_through_the_broker() {
    let mut rig = rig().await;
    let mut agent = Agent::spawn(rig.dir.path(), &rig.secrets.home, &rig.secrets.repo);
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
    let clear = format!(r#"{{"lease":"{lease}","headers":[]}}"#);
    for clears in [true, false] {
        agent.ask("page_headers", &set).await;
        let cmd = answer(&mut rig.worker, r#"{"active":1}"#).await;
        let want = format!(r#"[{{"name":"{NAME}","value":"{CANARY}"}}]"#);
        assert_eq!(cmd.get("headers").map(wire).as_deref(), Some(&*want));
        let reply = agent.hear().await;
        let ok = format!(
            r#""structuredContent":{{"ok":true,"tab":8,"origin":"{SITE}","headers":["{NAME}"]}}"#
        );
        assert!(reply.contains(&ok), "{reply}");
        assert!(
            !reply.contains(CANARY) && !reply.contains("secret://"),
            "{reply}"
        );
        if clears {
            agent.ask("page_headers", &clear).await;
            expect_clear(&mut rig.worker, 8).await;
            assert!(agent.hear().await.contains(r#""headers":[]"#));
        }
    }
    drop(agent);
    // #12983: the clear of the marks goes out beside that of the headers, in either order.
    let mut ops: Vec<String> = Vec::new();
    for _ in 0..2 {
        let cmd = answer(&mut rig.worker, r#"{"active":0}"#).await;
        ops.push(s(&cmd, "op").to_owned());
        if s(&cmd, "op") == "page_headers" {
            assert_eq!(cmd.get("origin"), Some(&Json::Null), "{}", wire(&cmd));
        }
    }
    ops.sort();
    assert_eq!(ops, ["page_headers", "tab_mark"]);
    rig.broker.close().await;
}
