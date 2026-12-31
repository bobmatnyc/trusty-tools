//! `page_headers` on a real [`Core`] with fake worker connections (#14102).

use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::net::UnixStream;
use tokio::sync::Notify;
use trusty_secrets::{SecretKey, SecretValue, SiteOrigin};

use super::*;
use crate::broker::{Broker, BrokerOptions, Claim, SessionRef};
use crate::headers_grant::{Resolve, Token, VaultFault};
use crate::pages_netcap_masks::CaptureMasks;
use crate::pages_netcap_redact::Counts;
use crate::pairing::Route;
use crate::peer_conn::Peer;
use crate::vault::MemoryKeyStore;

const CANARY: &str = "CANARY 14102 wiring";

fn route() -> Route {
    Route {
        profile: "p".into(),
        email: "a@example.com".into(),
        workflow: None,
        url: None,
        account: None,
        browser_key: "k".into(),
        ticket: None,
    }
}

fn owner() -> Owner {
    Owner {
        generation: "gen".into(),
        tab: 7,
        grant: "g-1".into(),
        session: 1,
    }
}

/// The lease of `session` on tab 7.
fn claim(session: u64) -> Claim {
    Claim {
        generation: "gen".into(),
        tab: 7,
        owner: format!("owner-{session}"),
        owner_session: session,
        token: format!("lease-{session}"),
        deadline: f64::MAX,
        busy: false,
        document: None,
        origin: None,
        indicator: false,
    }
}

/// A broker with worker `gen`, grant `g-1` and session 1, which leases tab 7.
fn rig() -> (tempfile::TempDir, Broker, UnixStream) {
    let dir = tempfile::tempdir().expect("tempdir");
    let private = std::fs::Permissions::from_mode(0o700);
    std::fs::set_permissions(dir.path(), private).expect("chmod");
    let options = BrokerOptions::new(dir.path(), Box::new(MemoryKeyStore::new()));
    let broker = Broker::start(options).expect("start");
    let (ours, worker) = UnixStream::pair().expect("pair");
    let (_, writer) = ours.into_split();
    let peer = Peer::new(writer, &route(), "inc".into(), "gen".into());
    {
        let mut inner = broker.core().lock();
        inner.peers.push(peer);
        inner.sessions.push(SessionRef {
            id: 1,
            profile: "p".into(),
            kill: Arc::new(Notify::new()),
        });
        inner.grants.push(grant());
        inner.claims.push(claim(1));
    }
    (dir, broker, worker)
}

fn grant() -> Grant {
    Grant {
        ident: "g-1".into(),
        scope: "profile".into(),
        route: route(),
        tab: None,
        generation: Some("gen".into()),
        incarnation: Some("inc".into()),
        sessions: vec![1],
        active: true,
        away: false,
        reason: None,
        last_used: 0.0,
    }
}

async fn read_json(s: &mut UnixStream) -> Json {
    let mut head = [0u8; 4];
    let read = tokio::time::timeout(Duration::from_secs(5), s.read_exact(&mut head));
    read.await.expect("a command within 5 s").expect("head");
    let mut body = vec![0u8; u32::from_ne_bytes(head) as usize];
    s.read_exact(&mut body).await.expect("body");
    Json::parse(&body).expect("json")
}

/// Does a capture that starts now hide the value?
fn masked(core: &Core) -> bool {
    let masks: Arc<CaptureMasks> = core.headers.watch();
    let raw = Json::object([("status_text", Json::from(CANARY))]);
    let seen = masks.entry(&raw, &mut Counts::default());
    seen.is_some_and(|e| !e.dumps(false).expect("dumps").contains(CANARY))
}

/// A vault that holds only [`CANARY`], and a worker that confirms one header.
struct Yes;

impl Resolve for Yes {
    fn resolve(&self, _: &SecretKey, _: &SiteOrigin, _: &Token) -> Result<SecretValue, VaultFault> {
        Ok(SecretValue::new(CANARY))
    }
}

impl Worker for Yes {
    fn live(&self, _: &Owner) -> Result<(), Refusal> {
        Ok(())
    }
    async fn send(&self, _: Command) -> Result<Json, Refusal> {
        Ok(Json::object([("active", Json::Int(1))]))
    }
    fn drop_connection(&self, _: &str) {}
}

/// A call that sets one header.
fn one() -> Json {
    let row = Json::object([
        ("name", Json::from("X-Preview")),
        ("value_ref", Json::from("secret://OPEN_KEY")),
        ("grant", Json::from("ab".repeat(32))),
    ]);
    Json::object([
        ("origin", Json::from("https://app.example.test")),
        ("headers", Json::Array(vec![row])),
    ])
}

/// Put one confirmed set on the record.
async fn put(core: &Core) {
    let request = one();
    let who = owner();
    let set = core.headers.run(&who, &request, Arc::new(Yes), &Yes);
    set.await.expect("set");
    assert!(masked(core), "the set is on the record");
}

#[tokio::test]
async fn a_set_needs_its_grant_its_session_and_its_connection() {
    let (_dir, broker, _worker) = rig();
    let core = broker.core();
    let workers = Workers(Arc::clone(core));
    let code = |owner: &Owner| workers.live(owner).map_err(|gone| gone.code);
    let ended = || Err("GrantEnded".to_owned());
    assert_eq!(code(&owner()), Ok(()));
    let grant = Owner {
        grant: "g-2".into(),
        ..owner()
    };
    let session = Owner {
        session: 2,
        ..owner()
    };
    let link = Owner {
        generation: "older".into(),
        ..owner()
    };
    assert_eq!(code(&grant), ended());
    assert_eq!(code(&session), ended());
    assert_eq!(code(&link), Err("BrowserDisconnected".to_owned()));
    core.retire(&mut core.lock(), "g-1", "revoked");
    assert_eq!(code(&owner()), ended(), "an ended grant");
    assert_eq!(code(&link), ended(), "an ended grant, the link gone too");
    broker.close().await;
}

/// A set that lost its tab during the vault read must not land on the tab of
/// the session that took it.
#[tokio::test]
async fn a_set_needs_its_own_lease_on_the_tab() {
    let (_dir, broker, mut worker) = rig();
    let core = broker.core();
    let request = one();
    for held in [None, Some(claim(2)), Some(Claim { tab: 8, ..claim(1) })] {
        core.lock().claims = held.into_iter().collect();
        let (who, workers) = (owner(), Workers(Arc::clone(core)));
        let set = core.headers.run(&who, &request, Arc::new(Yes), &workers);
        assert_eq!(set.await.expect_err("no lease").code, "StaleLease");
        assert!(!masked(core), "a refused set stays on the record");
    }
    let clear = Json::object([("headers", Json::Array(Vec::new()))]);
    let (who, workers) = (owner(), Workers(Arc::clone(core)));
    let late = core.headers.run(&who, &clear, Arc::new(Yes), &workers);
    assert_eq!(late.await.expect_err("no lease").code, "StaleLease");
    let sent = tokio::time::timeout(Duration::from_millis(200), worker.read_u8()).await;
    assert!(sent.is_err(), "a command reached the worker");
    broker.close().await;
}

/// A worker that never answers, so its command holds the gate.
struct Stuck;

impl Worker for Stuck {
    fn live(&self, _: &Owner) -> Result<(), Refusal> {
        Ok(())
    }
    async fn send(&self, _: Command) -> Result<Json, Refusal> {
        std::future::pending().await
    }
    fn drop_connection(&self, _: &str) {}
}

/// The connection stays here, so only `select` itself can end the new lease.
#[tokio::test]
async fn a_takeover_that_gets_no_turn_leaves_no_lease() {
    let (_dir, broker, _worker) = rig();
    let core = broker.core();
    put(core).await;
    core.lock().claims.clear();
    let session = Session {
        id: 2,
        owner: "owner-2".into(),
        grant: "g-1".into(),
        journal: Default::default(),
        captures: Vec::new(),
        opened: Vec::new(),
        pid: None,
    };
    let elsewhere = Owner { tab: 8, ..owner() };
    let clear = Json::object([("headers", Json::Array(Vec::new()))]);
    let stuck = core.headers.run(&elsewhere, &clear, Arc::new(Yes), &Stuck);
    let grant = grant();
    let taken = tokio::select! {
        biased;
        _ = stuck => panic!("the stuck clear answered"),
        taken = crate::pages_select::select(core, &session, &grant, 7) => taken,
        () = tokio::time::sleep(Duration::from_secs(5)) => panic!("an unbounded wait"),
    };
    assert!(core.lock().claims.is_empty(), "a lease");
    let want = Refusal::new("HeadersFailed")
        .with("tab", 7_i64)
        .with("reason", UNCLEARED)
        .with("retryable", true);
    assert_eq!(taken.err(), Some(Stop::Refused(want)));
    assert_eq!(core.lock().peers.len(), 1, "the connection was dropped");
    assert!(masked(core), "the headers are still in force");
    broker.close().await;
}

/// The record ends with the connection, and nothing is sent.
#[tokio::test]
async fn a_lost_connection_drops_the_record() {
    let (_dir, broker, mut worker) = rig();
    let core = broker.core();
    put(core).await;
    Workers(Arc::clone(core)).drop_connection("other");
    assert!(masked(core), "another connection ended");
    Workers(Arc::clone(core)).drop_connection("gen");
    assert!(!masked(core), "the record outlived its connection");
    assert!(core.lock().peers.is_empty());
    let sent = tokio::time::timeout(Duration::from_millis(200), worker.read_u8()).await;
    assert!(!matches!(sent, Ok(Ok(_))), "a frame followed the loss");
    broker.close().await;
}

/// `retire` runs under the `Core` lock and returns at once; the clear follows.
#[tokio::test]
async fn a_grant_end_never_waits_for_the_worker() {
    let (_dir, broker, mut worker) = rig();
    let core = broker.core();
    put(core).await;
    // No await between the lock and the check: `retire` cannot have settled.
    core.retire(&mut core.lock(), "g-1", "revoked");
    assert!(
        masked(core),
        "the value stays hidden until the clear is confirmed"
    );
    let mut ops = Vec::new();
    for _ in 0..2 {
        let cmd = read_json(&mut worker).await;
        ops.push(cmd.get("op").and_then(Json::as_str).expect("op").to_owned());
    }
    ops.sort();
    assert_eq!(ops, ["grant_end", headers::OP]);
    broker.close().await;
}

/// A call that failed validation may hold a literal anywhere.
#[test]
fn a_refused_call_is_audited_without_its_input() {
    let parse = |s: &str| Json::parse(s.as_bytes()).expect("json");
    let token = "ab".repeat(32);
    let row = |name: &str, value_ref: &str| {
        format!(r#"{{"name":"{name}","value_ref":"{value_ref}","grant":"{token}"}}"#)
    };
    let call = |origin: &str, rows: &str| {
        let text =
            format!(r#"{{"op":"page_headers","lease":"L","origin":{origin},"headers":[{rows}]}}"#);
        audited(headers::OP, &parse(&text))
    };
    let site = r#""https://app.example.test:8443""#;
    let good = row("X-Preview", "secret://OPEN_KEY");
    let names = Json::Array(vec![Json::from("X-Preview")]);
    let origin = Json::from("https://app.example.test:8443");
    assert_eq!(call(site, &good), (Some(origin), Some(names)));
    assert_eq!(call("null", ""), (None, Some(Json::Array(Vec::new()))));
    let literal = row("X-Preview", CANARY);
    let spaced = row(CANARY, "secret://OPEN_KEY");
    let elsewhere = format!(r#""https://{CANARY}.test""#);
    for (origin, rows) in [(site, &literal), (site, &spaced), (&elsewhere, &good)] {
        assert_eq!(call(origin, rows), (None, None));
    }
    assert_eq!(
        audited("page_read", &parse(r#"{"op":"page_read"}"#)),
        (None, None)
    );
}
