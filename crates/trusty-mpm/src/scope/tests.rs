//! Tests for `crate::scope` (#14699): grants, the registry, caller
//! resolution and the method bodies, over a fake process table and store.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use serde_json::json;
use trusty_secrets::ancestry::{ProcessError, ProcessTable, StartTime};

use super::caller::{MAX_WALK, Peer, caller_binding};
use super::grant::{GrantVerbs, MAX_GRANT_TTL, Refusal, Verb, parse_ttl};
use super::ops::{self, Liveness, ScopeEnv};
use super::registry::{
    Binding, IssueRequest, MAX_CHAIN, RegisterRefusal, Root, ScopeRegistry, ScopeSessionKind,
};
use super::wire::{ChainEntry, CheckParams, IssueParams, LookupParams, LookupResult, RevokeParams};
use crate::runtime::RuntimeKind;
use crate::session_manager::{ManagedSessionId, SessionKind};

const T0: u64 = 1_800_000_000;

/// One fake process: parent, raw start time, start in Unix seconds and in
/// Unix microseconds (the raw value unless set, as on macOS).
#[derive(Clone, Copy)]
struct Proc {
    parent: u32,
    start: u64,
    secs: u64,
    micros: u64,
}

/// A process table the test controls; a pid it lacks is unreadable.
#[derive(Default)]
struct FakeTable {
    procs: Mutex<HashMap<u32, Proc>>,
}

impl FakeTable {
    fn with(procs: &[(u32, u32, u64)]) -> Self {
        let t = Self::default();
        for &(pid, parent, start) in procs {
            t.put(pid, parent, start);
        }
        t
    }

    fn put(&self, pid: u32, parent: u32, start: u64) {
        self.procs.lock().unwrap().insert(
            pid,
            Proc {
                parent,
                start,
                secs: T0 - 100,
                micros: start,
            },
        );
    }

    fn remove(&self, pid: u32) {
        self.procs.lock().unwrap().remove(&pid);
    }

    fn set_secs(&self, pid: u32, secs: u64) {
        if let Some(p) = self.procs.lock().unwrap().get_mut(&pid) {
            p.secs = secs;
        }
    }

    /// Give `pid` a Unix-microsecond start unlike its raw one, as on Linux.
    fn set_micros(&self, pid: u32, micros: u64) {
        if let Some(p) = self.procs.lock().unwrap().get_mut(&pid) {
            p.micros = micros;
        }
    }

    fn get(&self, pid: u32) -> Result<Proc, ProcessError> {
        self.procs
            .lock()
            .unwrap()
            .get(&pid)
            .copied()
            .ok_or(ProcessError::Unreadable { pid })
    }
}

impl ProcessTable for FakeTable {
    fn parent(&self, pid: u32) -> Result<u32, ProcessError> {
        Ok(self.get(pid)?.parent)
    }
    fn start_time(&self, pid: u32) -> Result<StartTime, ProcessError> {
        Ok(StartTime::from_raw(self.get(pid)?.start))
    }
    fn start_unix_secs(&self, pid: u32) -> Result<u64, ProcessError> {
        Ok(self.get(pid)?.secs)
    }
    fn start_unix_micros(&self, pid: u32) -> Result<u64, ProcessError> {
        Ok(self.get(pid)?.micros)
    }
}

/// A [`ScopeEnv`] over a fake table, a settable clock and a liveness map
/// (a session it lacks has ended).
struct FakeEnv {
    registry: ScopeRegistry,
    table: FakeTable,
    now: Mutex<SystemTime>,
    live: Mutex<HashMap<ManagedSessionId, Liveness>>,
}

impl FakeEnv {
    fn advance(&self, by: Duration) {
        let mut now = self.now.lock().unwrap();
        *now += by;
    }
    fn set_live(&self, id: ManagedSessionId, l: Liveness) {
        self.live.lock().unwrap().insert(id, l);
    }
}

impl ScopeEnv for FakeEnv {
    fn registry(&self) -> &ScopeRegistry {
        &self.registry
    }
    fn table(&self) -> &dyn ProcessTable {
        &self.table
    }
    fn now(&self) -> SystemTime {
        *self.now.lock().unwrap()
    }
    async fn liveness(&self, session: &ManagedSessionId) -> Liveness {
        self.live
            .lock()
            .unwrap()
            .get(session)
            .copied()
            .unwrap_or(Liveness::Ended)
    }
}

/// Session A (PM, root 100), B (PM, root 200), M (micro, root 300).
/// Processes: 101 claude under A's pane 100, 102 a shell under 101; 201
/// under 200; 301 under 300; 900 stray under launchd.
struct World {
    env: FakeEnv,
    a: ManagedSessionId,
    b: ManagedSessionId,
    m: ManagedSessionId,
}

fn root(pid: u32, start: u64) -> Root {
    Root {
        pid,
        start: StartTime::from_raw(start),
    }
}

fn bind(id: ManagedSessionId, kind: ScopeSessionKind, palace: &str, r: Root) -> Binding {
    Binding {
        session_id: id,
        kind,
        palace_id: palace.to_owned(),
        root: r,
    }
}

fn world() -> World {
    let table = FakeTable::with(&[
        (100, 50, 1_000),
        (101, 100, 1_001),
        (102, 101, 1_002),
        (200, 50, 2_000),
        (201, 200, 2_001),
        (300, 50, 3_000),
        (301, 300, 3_001),
        (50, 1, 500),
        (900, 1, 9_000),
    ]);
    let registry = ScopeRegistry::new();
    let (a, b, m) = (
        ManagedSessionId::new(),
        ManagedSessionId::new(),
        ManagedSessionId::new(),
    );
    registry
        .register(bind(a, ScopeSessionKind::Pm, "palace-a", root(100, 1_000)))
        .unwrap();
    registry
        .register(bind(b, ScopeSessionKind::Pm, "palace-b", root(200, 2_000)))
        .unwrap();
    registry
        .register(bind(
            m,
            ScopeSessionKind::Micro,
            "palace-m",
            root(300, 3_000),
        ))
        .unwrap();
    let env = FakeEnv {
        registry,
        table,
        now: Mutex::new(SystemTime::UNIX_EPOCH + Duration::from_secs(T0)),
        live: Mutex::new(HashMap::new()),
    };
    for id in [a, b, m] {
        env.set_live(id, Liveness::Live);
    }
    World { env, a, b, m }
}

fn peer(pid: u32) -> Peer {
    Peer::Kernel { pid, seen_at: T0 }
}

fn issue_params(grantee: ManagedSessionId, palace: &str, verbs: &[&str], ttl: u64) -> IssueParams {
    IssueParams {
        grantee_session_id: grantee.to_string(),
        target_palace_id: palace.to_owned(),
        verbs: verbs.iter().map(|v| (*v).to_owned()).collect(),
        ttl_secs: ttl,
    }
}

fn check(env: &FakeEnv, session: ManagedSessionId, palace: &str, verb: &str) -> Option<String> {
    let r = futures_block(ops::grant_check(
        env,
        CheckParams {
            session_id: session.to_string(),
            palace_id: palace.to_owned(),
            verb: verb.to_owned(),
        },
    ));
    assert_eq!(
        r.allowed,
        r.grant_id.is_some(),
        "allowed and grant_id agree"
    );
    r.grant_id
}

fn lookup(env: &FakeEnv, chain: &[(u32, u64)]) -> LookupResult {
    futures_block(ops::binding_lookup(
        env,
        LookupParams {
            chain: chain
                .iter()
                .map(|&(pid, start_time_us)| ChainEntry { pid, start_time_us })
                .collect(),
        },
    ))
}

/// Run a future to completion on a fresh current-thread runtime.
fn futures_block<F: std::future::Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("runtime")
        .block_on(f)
}

/// A read grant from A to B for palace-a.
fn grant_b_read_a(w: &World) -> String {
    futures_block(ops::grant_issue(
        &w.env,
        &peer(102),
        issue_params(w.b, "palace-a", &["read"], 600),
    ))
    .expect("issue")
    .grant_id
}

// ── grant.rs ────────────────────────────────────────────────────────────────

#[test]
fn verb_sets_parse_only_read_or_read_write() {
    let v =
        |names: &[&str]| GrantVerbs::parse(&names.iter().map(|s| (*s).into()).collect::<Vec<_>>());
    assert_eq!(v(&["read"]).unwrap().names(), ["read"]);
    assert_eq!(v(&["write", "read"]).unwrap().names(), ["read", "write"]);
    assert!(!v(&["read"]).unwrap().allows(Verb::Write));
    for bad in [
        &[][..],
        &["write"],
        &["read", "read"],
        &["read", "admin"],
        &["READ"],
    ] {
        assert_eq!(v(bad), Err(Refusal::InvalidVerbs), "{bad:?}");
    }
}

#[test]
fn refusal_codes_are_distinct() {
    let all = [
        Refusal::NoPeer(String::new()),
        Refusal::CallerUnbound(String::new()),
        Refusal::NotPm("micro"),
        Refusal::GranteeNotBound,
        Refusal::InvalidPalace,
        Refusal::InvalidVerbs,
        Refusal::InvalidTtl,
        Refusal::GrantNotFound,
        Refusal::Unavailable,
    ];
    let codes: std::collections::HashSet<_> = all.iter().map(Refusal::code).collect();
    assert_eq!(codes.len(), all.len());
}

#[test]
fn ttl_parses_units_and_refuses_junk() {
    assert_eq!(parse_ttl("600"), Ok(600));
    assert_eq!(parse_ttl("30m"), Ok(1_800));
    assert_eq!(parse_ttl("2h"), Ok(7_200));
    assert_eq!(parse_ttl("1d"), Ok(86_400));
    for bad in [
        "",
        "0",
        "0h",
        "h",
        "5w",
        "-5m",
        "1.5h",
        "99999999999999999999d",
    ] {
        assert!(parse_ttl(bad).is_err(), "{bad:?}");
    }
}

// ── registry.rs ─────────────────────────────────────────────────────────────

#[test]
fn scope_kind_maps_every_session_kind() {
    use ScopeSessionKind as K;
    assert_eq!(K::of(SessionKind::Ordinary, RuntimeKind::ClaudeCode), K::Pm);
    assert_eq!(K::of(SessionKind::Ordinary, RuntimeKind::Tcode), K::Pm);
    assert_eq!(
        K::of(SessionKind::Ordinary, RuntimeKind::TcodeMicro),
        K::Micro
    );
    assert_eq!(
        K::of(SessionKind::Architect, RuntimeKind::ClaudeCode),
        K::Supervisor
    );
    assert_eq!(
        K::of(SessionKind::ArchitectAux, RuntimeKind::ClaudeCode),
        K::SupervisorAux
    );
    assert_eq!(
        K::of(SessionKind::Unknown, RuntimeKind::ClaudeCode),
        K::Unknown
    );
}

#[test]
fn a_second_registration_never_changes_the_palace() {
    let w = world();
    let again = bind(w.a, ScopeSessionKind::Pm, "palace-b", root(100, 1_000));
    assert_eq!(
        w.env.registry.register(again),
        Err(RegisterRefusal::AlreadyBound)
    );
    let other = bind(
        ManagedSessionId::new(),
        ScopeSessionKind::Pm,
        "palace-x",
        root(100, 1_000),
    );
    assert_eq!(
        w.env.registry.register(other),
        Err(RegisterRefusal::RootTaken(w.a))
    );
    let bad = bind(
        ManagedSessionId::new(),
        ScopeSessionKind::Pm,
        "Not A Palace",
        root(7, 7),
    );
    assert_eq!(
        w.env.registry.register(bad),
        Err(RegisterRefusal::InvalidPalace)
    );
    assert_eq!(w.env.registry.binding(&w.a).unwrap().palace_id, "palace-a");
}

#[test]
fn a_resume_moves_the_root_and_keeps_the_palace() {
    let w = world();
    assert!(w.env.registry.rebind_root(&w.a, root(110, 1_100)));
    let b = w.env.registry.binding(&w.a).unwrap();
    assert_eq!(
        (b.root, b.palace_id.as_str()),
        (root(110, 1_100), "palace-a")
    );
    // A root another session holds, or a session never bound, is refused.
    assert!(!w.env.registry.rebind_root(&w.a, root(200, 2_000)));
    assert!(
        !w.env
            .registry
            .rebind_root(&ManagedSessionId::new(), root(5, 5))
    );
}

#[test]
fn a_poisoned_registry_refuses_and_denies_everything() {
    let w = world();
    let grant = grant_b_read_a(&w);
    w.env.registry.poison();
    let fresh = bind(
        ManagedSessionId::new(),
        ScopeSessionKind::Pm,
        "palace-z",
        root(8, 8),
    );
    assert_eq!(
        w.env.registry.register(fresh),
        Err(RegisterRefusal::Unavailable)
    );
    assert!(!lookup(&w.env, &[(100, 1_000)]).bound);
    assert_eq!(check(&w.env, w.b, "palace-a", "read"), None);
    let issued = futures_block(ops::grant_issue(
        &w.env,
        &peer(102),
        issue_params(w.b, "palace-a", &["read"], 60),
    ));
    assert!(
        matches!(issued, Err(Refusal::CallerUnbound(_))),
        "{issued:?}"
    );
    let revoked = futures_block(ops::grant_revoke(
        &w.env,
        &peer(102),
        RevokeParams { grant_id: grant },
    ));
    assert!(revoked.is_err(), "{revoked:?}");
    let listed = futures_block(ops::grant_list(&w.env, &peer(102)));
    assert!(listed.is_err(), "{listed:?}");
}

// ── caller.rs ───────────────────────────────────────────────────────────────

#[test]
fn caller_under_a_registered_root_is_that_session() {
    let w = world();
    let r = &w.env.registry;
    assert_eq!(
        caller_binding(r, &w.env.table, &peer(102))
            .unwrap()
            .session_id,
        w.a
    );
    assert_eq!(
        caller_binding(r, &w.env.table, &peer(100))
            .unwrap()
            .session_id,
        w.a
    );
    assert_eq!(
        caller_binding(r, &w.env.table, &peer(201))
            .unwrap()
            .session_id,
        w.b
    );
}

#[test]
fn caller_with_no_peer_is_refused() {
    let w = world();
    let got = caller_binding(&w.env.registry, &w.env.table, &Peer::from_socket(None));
    assert!(matches!(got, Err(Refusal::NoPeer(_))), "{got:?}");
}

#[test]
fn caller_with_a_reused_pid_is_refused() {
    let w = world();
    w.env.table.set_secs(102, T0 + 1);
    let got = caller_binding(&w.env.registry, &w.env.table, &peer(102));
    assert!(matches!(got, Err(Refusal::CallerUnbound(_))), "{got:?}");
}

#[test]
fn caller_with_an_unreadable_hop_is_refused() {
    let w = world();
    // 102's parent 101 cannot be read, so the walk never reaches root 100.
    w.env.table.remove(101);
    let got = caller_binding(&w.env.registry, &w.env.table, &peer(102));
    assert!(matches!(got, Err(Refusal::CallerUnbound(_))), "{got:?}");
    // An unreadable peer is refused too.
    let got = caller_binding(&w.env.registry, &w.env.table, &peer(4242));
    assert!(matches!(got, Err(Refusal::CallerUnbound(_))), "{got:?}");
}

#[test]
fn caller_reaching_launchd_is_unbound() {
    let w = world();
    let got = caller_binding(&w.env.registry, &w.env.table, &peer(900));
    assert!(matches!(got, Err(Refusal::CallerUnbound(_))), "{got:?}");
    // A pid that names root 100 but with another start time is a reused pid.
    w.env.table.put(100, 50, 1_999);
    let got = caller_binding(&w.env.registry, &w.env.table, &peer(102));
    assert!(matches!(got, Err(Refusal::CallerUnbound(_))), "{got:?}");
}

#[test]
fn caller_chain_past_the_cap_is_refused() {
    let w = world();
    // A chain of MAX_WALK + 1 processes above root 100.
    let base = 10_000u32;
    let depth = u32::try_from(MAX_WALK).unwrap() + 1;
    w.env.table.put(base, 100, 1);
    for i in 1..=depth {
        w.env.table.put(base + i, base + i - 1, 1);
    }
    let got = caller_binding(&w.env.registry, &w.env.table, &peer(base + depth));
    assert!(matches!(got, Err(Refusal::CallerUnbound(_))), "{got:?}");
    // A self-parented pid ends the walk unbound.
    w.env.table.put(777, 777, 7);
    let got = caller_binding(&w.env.registry, &w.env.table, &peer(777));
    assert!(matches!(got, Err(Refusal::CallerUnbound(_))), "{got:?}");
}

// ── ops: binding_lookup ─────────────────────────────────────────────────────

#[test]
fn ops_lookup_returns_the_registered_session_and_its_palace() {
    let w = world();
    let got = lookup(
        &w.env,
        &[(102, 1_002), (101, 1_001), (100, 1_000), (50, 500)],
    );
    assert_eq!(
        serde_json::to_value(&got).unwrap(),
        json!({"bound": true, "root_pid": 100, "root_start_time_us": 1_000,
            "session_id": w.a.to_string(), "session_kind": "pm", "palace_id": "palace-a"})
    );
    // The nearest registered root wins.
    let got = lookup(&w.env, &[(301, 3_001), (300, 3_000), (100, 1_000)]);
    assert_eq!(got.session_id, Some(w.m.to_string()));
    assert_eq!(got.session_kind.as_deref(), Some("micro"));
}

#[test]
fn ops_lookup_with_a_start_time_mismatch_is_unbound() {
    let w = world();
    let got = lookup(&w.env, &[(102, 1_002), (101, 1_001), (100, 1_234)]);
    assert_eq!(serde_json::to_value(&got).unwrap(), json!({"bound": false}));
}

#[test]
fn ops_lookup_of_an_unregistered_chain_is_unbound() {
    let w = world();
    assert!(!lookup(&w.env, &[(900, 9_000), (1, 0)]).bound);
    assert!(!lookup(&w.env, &[]).bound);
    let long: Vec<(u32, u64)> = (0..=MAX_CHAIN)
        .map(|i| (100 + u32::try_from(i).unwrap(), 1))
        .collect();
    let mut long = long;
    long.push((100, 1_000));
    assert!(
        !lookup(&w.env, &long).bound,
        "a chain past the cap is unbound"
    );
}

#[test]
fn ops_lookup_of_an_ended_session_is_unbound() {
    let w = world();
    w.env.set_live(w.a, Liveness::Ended);
    assert!(!lookup(&w.env, &[(100, 1_000)]).bound);
    w.env.set_live(w.a, Liveness::Unknown);
    assert!(!lookup(&w.env, &[(100, 1_000)]).bound);
}

/// #14699: on Linux the raw start is clock ticks since boot and the wire
/// carries Unix microseconds. Pane 400 started 123.45 s after a boot at
/// `T0 - 1_000` s: 12_345 ticks at 100 Hz, and
/// `(T0 - 1_000) * 1_000_000 + 123_450_000` microseconds.
#[test]
fn ops_lookup_binds_a_linux_tick_root_named_in_microseconds() {
    let w = world();
    let ticks = 12_345;
    let micros = (T0 - 1_000) * 1_000_000 + 123_450_000;
    w.env.table.put(400, 50, ticks);
    w.env.table.set_micros(400, micros);
    w.env.table.put(401, 400, 12_346);
    w.env
        .table
        .set_micros(401, (T0 - 1_000) * 1_000_000 + 123_460_000);
    let l = ManagedSessionId::new();
    w.env
        .registry
        .register(bind(l, ScopeSessionKind::Pm, "palace-l", root(400, ticks)))
        .unwrap();
    w.env.set_live(l, Liveness::Live);
    let got = lookup(
        &w.env,
        &[(401, (T0 - 1_000) * 1_000_000 + 123_460_000), (400, micros)],
    );
    assert!(got.bound, "the microsecond chain must bind: {got:?}");
    assert_eq!(got.session_id, Some(l.to_string()));
    assert_eq!(got.root_start_time_us, Some(micros), "echoed as sent");
    // The tick value itself on the wire names no process.
    assert!(!lookup(&w.env, &[(400, ticks)]).bound);
}

#[test]
fn ops_lookup_of_a_pid_whose_start_cannot_be_read_is_unbound() {
    let w = world();
    w.env.table.remove(100);
    assert!(!lookup(&w.env, &[(102, 1_002), (101, 1_001), (100, 1_000)]).bound);
}

// ── ops: grant_issue ────────────────────────────────────────────────────────

#[test]
fn ops_issue_from_a_pm_succeeds_and_checks() {
    let w = world();
    let out = futures_block(ops::grant_issue(
        &w.env,
        &peer(102),
        issue_params(w.b, "palace-a", &["read"], 600),
    ))
    .expect("a PM issues");
    assert_eq!(out.expires_at, "2027-01-15T08:10:00Z");
    assert_eq!(check(&w.env, w.b, "palace-a", "read"), Some(out.grant_id));
    // The TTL is capped.
    let capped = futures_block(ops::grant_issue(
        &w.env,
        &peer(102),
        issue_params(w.b, "palace-z", &["read"], 10 * MAX_GRANT_TTL.as_secs()),
    ))
    .unwrap();
    let cap = SystemTime::UNIX_EPOCH + Duration::from_secs(T0) + MAX_GRANT_TTL;
    assert_eq!(capped.expires_at, super::wire::rfc3339(cap));
}

#[test]
fn ops_issue_from_a_non_pm_is_refused() {
    let w = world();
    let got = futures_block(ops::grant_issue(
        &w.env,
        &peer(301),
        issue_params(w.b, "palace-a", &["read"], 60),
    ));
    assert_eq!(got, Err(Refusal::NotPm("micro")));
    // An unbound caller is refused, and nothing was issued either way.
    let got = futures_block(ops::grant_issue(
        &w.env,
        &peer(900),
        issue_params(w.b, "palace-a", &["read"], 60),
    ));
    assert!(matches!(got, Err(Refusal::CallerUnbound(_))), "{got:?}");
    assert_eq!(check(&w.env, w.b, "palace-a", "read"), None);
}

#[test]
fn ops_issue_without_a_peer_is_refused() {
    let w = world();
    let got = futures_block(ops::grant_issue(
        &w.env,
        &Peer::from_socket(None),
        issue_params(w.b, "palace-a", &["read"], 60),
    ));
    assert!(matches!(got, Err(Refusal::NoPeer(_))), "{got:?}");
}

#[test]
fn ops_issue_to_an_ended_grantee_is_refused() {
    let w = world();
    let issue = |p| futures_block(ops::grant_issue(&w.env, &peer(102), p));
    w.env.set_live(w.b, Liveness::Ended);
    assert_eq!(
        issue(issue_params(w.b, "palace-a", &["read"], 60)),
        Err(Refusal::GranteeNotBound)
    );
    let stranger = ManagedSessionId::new();
    assert_eq!(
        issue(issue_params(stranger, "palace-a", &["read"], 60)),
        Err(Refusal::GranteeNotBound)
    );
    let mut junk = issue_params(w.b, "palace-a", &["read"], 60);
    junk.grantee_session_id = "not-a-uuid".into();
    assert_eq!(issue(junk), Err(Refusal::GranteeNotBound));
    // An issuer whose own session ended is refused.
    w.env.set_live(w.b, Liveness::Live);
    w.env.set_live(w.a, Liveness::Unknown);
    let got = issue(issue_params(w.b, "palace-a", &["read"], 60));
    assert!(matches!(got, Err(Refusal::CallerUnbound(_))), "{got:?}");
}

#[test]
fn issue_validates_every_field() {
    let w = world();
    let issue = |p| futures_block(ops::grant_issue(&w.env, &peer(102), p));
    assert_eq!(
        issue(issue_params(w.b, "Bad Palace", &["read"], 60)),
        Err(Refusal::InvalidPalace)
    );
    assert_eq!(
        issue(issue_params(w.b, "palace-a", &["write"], 60)),
        Err(Refusal::InvalidVerbs)
    );
    assert_eq!(
        issue(issue_params(w.b, "palace-a", &["read"], 0)),
        Err(Refusal::InvalidTtl)
    );
}

#[test]
fn a_pm_issues_and_a_non_pm_is_refused() {
    let w = world();
    let a = w.env.registry.binding(&w.a).unwrap();
    let m = w.env.registry.binding(&w.m).unwrap();
    let req = IssueRequest {
        grantee: w.b.to_string(),
        palace_id: "palace-a".into(),
        verbs: vec!["read".into()],
        ttl_secs: 60,
    };
    assert!(w.env.registry.issue(&a, &req, w.env.now()).is_ok());
    assert_eq!(
        w.env.registry.issue(&m, &req, w.env.now()),
        Err(Refusal::NotPm("micro"))
    );
}

// ── ops: grant_check ────────────────────────────────────────────────────────

#[test]
fn ops_check_is_true_only_for_the_exact_grant() {
    let w = world();
    let id = grant_b_read_a(&w);
    assert_eq!(check(&w.env, w.b, "palace-a", "read"), Some(id));
    assert_eq!(
        check(&w.env, w.m, "palace-a", "read"),
        None,
        "another session"
    );
    assert_eq!(
        check(&w.env, w.b, "palace-z", "read"),
        None,
        "another palace"
    );
    assert_eq!(
        check(&w.env, w.b, "palace-a", "write"),
        None,
        "write on a read grant"
    );
    assert_eq!(
        check(&w.env, w.b, "palace-a", "admin"),
        None,
        "unknown verb"
    );
    let r = futures_block(ops::grant_check(
        &w.env,
        CheckParams {
            session_id: "nope".into(),
            palace_id: "palace-a".into(),
            verb: "read".into(),
        },
    ));
    assert_eq!(
        serde_json::to_value(r).unwrap(),
        json!({"allowed": false, "grant_id": null})
    );
    w.env.advance(Duration::from_secs(600));
    assert_eq!(check(&w.env, w.b, "palace-a", "read"), None, "expired");
}

#[test]
fn check_is_true_only_for_the_exact_grant() {
    let w = world();
    let rw = futures_block(ops::grant_issue(
        &w.env,
        &peer(102),
        issue_params(w.b, "palace-a", &["read", "write"], 60),
    ))
    .unwrap();
    let now = w.env.now();
    assert_eq!(
        w.env
            .registry
            .check(&w.b, "palace-a", Verb::Write, now)
            .map(|g| g.grant_id),
        Some(rw.grant_id)
    );
    assert!(
        w.env
            .registry
            .check(&w.a, "palace-a", Verb::Read, now)
            .is_none()
    );
}

#[test]
fn only_the_issuer_revokes_and_a_revoked_grant_never_checks() {
    let w = world();
    let id = grant_b_read_a(&w);
    let b = w.env.registry.binding(&w.b).unwrap();
    let a = w.env.registry.binding(&w.a).unwrap();
    assert_eq!(
        w.env.registry.revoke(&b, &id, w.env.now()),
        Err(Refusal::GrantNotFound)
    );
    assert!(w.env.registry.revoke(&a, &id, w.env.now()).is_ok());
    assert_eq!(
        w.env.registry.revoke(&a, &id, w.env.now()),
        Err(Refusal::GrantNotFound)
    );
    assert_eq!(check(&w.env, w.b, "palace-a", "read"), None);
}

#[test]
fn ops_revoke_by_the_issuer_ends_the_grant() {
    let w = world();
    let id = grant_b_read_a(&w);
    let out = futures_block(ops::grant_revoke(
        &w.env,
        &peer(101),
        RevokeParams {
            grant_id: id.clone(),
        },
    ))
    .unwrap();
    assert_eq!(
        serde_json::to_value(out).unwrap(),
        json!({"revoked": true, "grant_id": id})
    );
    assert_eq!(check(&w.env, w.b, "palace-a", "read"), None, "revoked");
}

#[test]
fn ops_revoke_by_another_session_is_grant_not_found() {
    let w = world();
    let id = grant_b_read_a(&w);
    let got = futures_block(ops::grant_revoke(
        &w.env,
        &peer(201),
        RevokeParams {
            grant_id: id.clone(),
        },
    ));
    assert_eq!(got, Err(Refusal::GrantNotFound));
    let got = futures_block(ops::grant_revoke(
        &w.env,
        &Peer::from_socket(None),
        RevokeParams {
            grant_id: id.clone(),
        },
    ));
    assert!(matches!(got, Err(Refusal::NoPeer(_))), "{got:?}");
    assert_eq!(
        check(&w.env, w.b, "palace-a", "read"),
        Some(id),
        "still live"
    );
}

#[test]
fn ops_check_after_the_grantee_stops_is_false() {
    let w = world();
    grant_b_read_a(&w);
    w.env.set_live(w.b, Liveness::Ended);
    assert_eq!(check(&w.env, w.b, "palace-a", "read"), None);
    // The grant was dropped, so it stays false when the record reads live.
    w.env.set_live(w.b, Liveness::Live);
    assert_eq!(check(&w.env, w.b, "palace-a", "read"), None);
}

#[test]
fn grants_drop_when_the_grantee_stops() {
    let w = world();
    let id = grant_b_read_a(&w);
    let dropped = w.env.registry.drop_grants_of(&w.b);
    assert_eq!(
        dropped
            .iter()
            .map(|g| g.grant_id.clone())
            .collect::<Vec<_>>(),
        [id]
    );
    assert!(
        w.env.registry.binding(&w.b).is_some(),
        "the binding stays for a resume"
    );
    assert_eq!(check(&w.env, w.b, "palace-a", "read"), None);
}

#[test]
fn ops_check_when_the_root_process_is_gone_is_false() {
    let w = world();
    grant_b_read_a(&w);
    w.env.table.put(200, 50, 2_999); // pid 200 reused by another process
    assert_eq!(check(&w.env, w.b, "palace-a", "read"), None);
    w.env.table.put(200, 50, 2_000);
    assert_eq!(
        check(&w.env, w.b, "palace-a", "read"),
        None,
        "dropped, not restored"
    );
}

#[test]
fn ops_check_with_an_unreadable_store_is_false() {
    let w = world();
    let id = grant_b_read_a(&w);
    w.env.set_live(w.b, Liveness::Unknown);
    assert_eq!(check(&w.env, w.b, "palace-a", "read"), None);
    // Unknown denies but drops nothing.
    w.env.set_live(w.b, Liveness::Live);
    assert_eq!(check(&w.env, w.b, "palace-a", "read"), Some(id));
}

// ── ops: grant_list ─────────────────────────────────────────────────────────

#[test]
fn ops_list_shows_only_the_callers_grants() {
    let w = world();
    let id = grant_b_read_a(&w);
    futures_block(ops::grant_issue(
        &w.env,
        &peer(201),
        issue_params(w.a, "palace-b", &["read"], 60),
    ))
    .unwrap();
    let listed = futures_block(ops::grant_list(&w.env, &peer(102))).unwrap();
    assert_eq!(
        serde_json::to_value(listed).unwrap(),
        json!({"grants": [{"grant_id": id, "grantee_session_id": w.b.to_string(),
            "target_palace_id": "palace-a", "verbs": ["read"],
            "issued_at": "2027-01-15T08:00:00Z", "expires_at": "2027-01-15T08:10:00Z"}]})
    );
    let got = futures_block(ops::grant_list(&w.env, &peer(900)));
    assert!(matches!(got, Err(Refusal::CallerUnbound(_))), "{got:?}");
}

#[test]
fn grants_lists_only_the_callers_own() {
    let w = world();
    grant_b_read_a(&w);
    assert_eq!(w.env.registry.grants_by(&w.a, w.env.now()).len(), 1);
    assert!(w.env.registry.grants_by(&w.b, w.env.now()).is_empty());
}

// ── wire.rs ─────────────────────────────────────────────────────────────────

#[test]
fn wire_shapes_are_the_frozen_contract() {
    let lookup: LookupParams =
        serde_json::from_value(json!({"chain": [{"pid": 1, "start_time_us": 2}]})).unwrap();
    assert_eq!(
        lookup.chain,
        [ChainEntry {
            pid: 1,
            start_time_us: 2
        }]
    );
    assert!(
        serde_json::from_value::<LookupParams>(json!({"chain": [], "session_id": "x"})).is_err()
    );
    let issue: IssueParams = serde_json::from_value(json!({"grantee_session_id": "g",
        "target_palace_id": "p", "verbs": ["read"], "ttl_secs": 5}))
    .unwrap();
    assert_eq!(issue.ttl_secs, 5);
    // The issuer is never a param.
    assert!(
        serde_json::from_value::<IssueParams>(json!({"grantee_session_id": "g",
        "target_palace_id": "p", "verbs": ["read"], "ttl_secs": 5, "issuer": "x"}))
        .is_err()
    );
    assert!(
        serde_json::from_value::<CheckParams>(
            json!({"session_id": "s", "palace_id": "p", "verb": "read"})
        )
        .is_ok()
    );
    assert!(serde_json::from_value::<RevokeParams>(json!({"grant_id": "g"})).is_ok());
    assert!(serde_json::from_value::<super::wire::ListParams>(serde_json::Value::Null).is_ok());
}

// ── #14699: the worker kind ─────────────────────────────────────────────────

/// [`world`] plus W, a worker session: root 400, 401 under it, 402 under 401.
fn world_with_worker() -> (World, ManagedSessionId) {
    let w = world();
    for (pid, parent, start) in [(400, 50, 4_000), (401, 400, 4_001), (402, 401, 4_002)] {
        w.env.table.put(pid, parent, start);
    }
    let worker = ManagedSessionId::new();
    w.env
        .registry
        .register(bind(
            worker,
            ScopeSessionKind::Worker,
            "palace-w",
            root(400, 4_000),
        ))
        .unwrap();
    w.env.set_live(worker, Liveness::Live);
    (w, worker)
}

#[test]
fn spawn_kind_parses_pm_and_worker_and_refuses_junk() {
    use super::spawn_kind::{SpawnKind, UnknownSpawnKind};
    assert_eq!(SpawnKind::from_option(None), Ok(SpawnKind::Pm));
    assert_eq!(SpawnKind::from_option(Some("pm")), Ok(SpawnKind::Pm));
    assert_eq!(
        SpawnKind::from_option(Some("worker")),
        Ok(SpawnKind::Worker)
    );
    for bad in ["workr", "", "Worker", "PM", " worker", "supervisor"] {
        assert_eq!(
            SpawnKind::from_option(Some(bad)),
            Err(UnknownSpawnKind(bad.to_owned())),
            "{bad:?}"
        );
    }
    assert_eq!(ScopeSessionKind::Worker.as_str(), "worker");
}

#[test]
fn a_worker_is_refused_issue_to_another_session_and_to_itself() {
    let (w, worker) = world_with_worker();
    let issue = |grantee, palace| {
        futures_block(ops::grant_issue(
            &w.env,
            &peer(402),
            issue_params(grantee, palace, &["read", "write"], 600),
        ))
    };
    // To another session (B, a PM), for B's palace and for its own.
    assert_eq!(issue(w.b, "palace-b"), Err(Refusal::NotPm("worker")));
    assert_eq!(issue(w.b, "palace-w"), Err(Refusal::NotPm("worker")));
    // To itself, for another palace and for its own.
    assert_eq!(issue(worker, "palace-a"), Err(Refusal::NotPm("worker")));
    assert_eq!(issue(worker, "palace-w"), Err(Refusal::NotPm("worker")));
    // To a session that is not bound: still not_pm, never grantee_not_bound.
    let stranger = ManagedSessionId::new();
    assert_eq!(issue(stranger, "palace-a"), Err(Refusal::NotPm("worker")));
    // Nothing was issued.
    for (session, palace) in [
        (w.b, "palace-b"),
        (worker, "palace-a"),
        (worker, "palace-w"),
    ] {
        assert_eq!(check(&w.env, session, palace, "read"), None, "{palace}");
    }
    assert!(w.env.registry.grants_by(&worker, w.env.now()).is_empty());
    // The refusal is `not_pm_session`, the -32003 forbidden code.
    let refusal = Refusal::NotPm("worker");
    assert_eq!(refusal.code(), "not_pm_session");
    assert!(refusal.is_authority());
}

#[test]
fn a_worker_is_refused_revoke_and_list() {
    let (w, worker) = world_with_worker();
    let id = grant_b_read_a(&w);
    // Someone else's grant and an unknown id alike: not_pm, not grant_not_found.
    for grant_id in [id.clone(), "no-such-grant".to_owned()] {
        let got = futures_block(ops::grant_revoke(
            &w.env,
            &peer(401),
            RevokeParams { grant_id },
        ));
        assert_eq!(got, Err(Refusal::NotPm("worker")));
    }
    assert_eq!(
        check(&w.env, w.b, "palace-a", "read"),
        Some(id),
        "the grant stands"
    );
    // The registry refuses too, whoever calls it.
    let binding = w.env.registry.binding(&worker).unwrap();
    assert_eq!(
        w.env.registry.revoke(&binding, "x", w.env.now()),
        Err(Refusal::NotPm("worker"))
    );
    let listed = futures_block(ops::grant_list(&w.env, &peer(402)));
    assert!(
        matches!(listed, Err(Refusal::NotPm("worker"))),
        "{listed:?}"
    );
}

#[test]
fn ops_worker_issue_revoke_and_list_are_refused_not_pm() {
    let (w, worker) = world_with_worker();
    let issued = futures_block(ops::grant_issue(
        &w.env,
        &peer(400),
        issue_params(worker, "palace-a", &["read"], 60),
    ));
    let revoked = futures_block(ops::grant_revoke(
        &w.env,
        &peer(400),
        RevokeParams {
            grant_id: "g".into(),
        },
    ));
    let listed = futures_block(ops::grant_list(&w.env, &peer(400)));
    let codes = [
        issued.map(|_| ()).unwrap_err().code(),
        revoked.map(|_| ()).unwrap_err().code(),
        listed.map(|_| ()).unwrap_err().code(),
    ];
    assert_eq!(codes, ["not_pm_session"; 3]);
    // A PM still revokes and lists as before.
    let id = grant_b_read_a(&w);
    let listed = futures_block(ops::grant_list(&w.env, &peer(102))).unwrap();
    assert_eq!(listed.grants.len(), 1);
    assert!(
        futures_block(ops::grant_revoke(
            &w.env,
            &peer(102),
            RevokeParams { grant_id: id }
        ))
        .is_ok()
    );
}

#[test]
fn ops_pm_grants_a_worker_and_check_allows_exactly_that() {
    let (w, worker) = world_with_worker();
    let got = lookup(&w.env, &[(402, 4_002), (401, 4_001), (400, 4_000)]);
    assert_eq!(got.session_kind.as_deref(), Some("worker"));
    assert_eq!(got.palace_id.as_deref(), Some("palace-w"));
    assert_eq!(got.session_id, Some(worker.to_string()));

    let out = futures_block(ops::grant_issue(
        &w.env,
        &peer(102),
        issue_params(worker, "palace-a", &["read"], 600),
    ))
    .expect("a PM issues to a worker");
    assert_eq!(
        check(&w.env, worker, "palace-a", "read"),
        Some(out.grant_id)
    );
    // Exactly that palace and verb, for exactly that session.
    assert_eq!(check(&w.env, worker, "palace-a", "write"), None);
    assert_eq!(check(&w.env, worker, "palace-b", "read"), None);
    assert_eq!(check(&w.env, worker, "palace-w", "read"), None);
    assert_eq!(check(&w.env, w.b, "palace-a", "read"), None);
}

#[test]
fn a_bound_kind_never_changes() {
    let (w, worker) = world_with_worker();
    // A second registration, as a PM, with the same root or another.
    for r in [root(400, 4_000), root(410, 4_100)] {
        let again = bind(worker, ScopeSessionKind::Pm, "palace-w", r);
        assert_eq!(
            w.env.registry.register(again),
            Err(RegisterRefusal::AlreadyBound)
        );
    }
    // A reservation for a bound session is refused, either way round.
    assert!(!w.env.registry.reserve_worker(worker));
    assert!(!w.env.registry.reserve_worker(w.a));
    assert_eq!(
        w.env.registry.binding(&w.a).unwrap().kind,
        ScopeSessionKind::Pm
    );
    // A resume moves the root and keeps the kind.
    assert!(w.env.registry.rebind_root(&worker, root(400, 4_000)));
    assert_eq!(
        w.env.registry.binding(&worker).unwrap().kind,
        ScopeSessionKind::Worker
    );
    // No socket param can name a kind or an issuer: the frame is refused.
    assert!(
        serde_json::from_value::<IssueParams>(json!({"grantee_session_id": "g",
            "target_palace_id": "p", "verbs": ["read"], "ttl_secs": 5,
            "session_kind": "pm"}))
        .is_err()
    );
    assert_eq!(
        lookup(&w.env, &[(402, 4_002), (401, 4_001), (400, 4_000)])
            .session_kind
            .as_deref(),
        Some("worker")
    );
    let got = futures_block(ops::grant_issue(
        &w.env,
        &peer(402),
        issue_params(worker, "palace-w", &["read"], 60),
    ));
    assert_eq!(got, Err(Refusal::NotPm("worker")));
}

/// #14843: the worker sandbox reads [`ScopeRegistry::is_worker`] at launch,
/// so a taken reservation (a failed registration takes it too) must not turn
/// the worker back into a PM; a session never reserved is not a worker.
#[test]
fn a_worker_stays_a_worker_after_its_reservation_is_taken_14843() {
    let registry = ScopeRegistry::new();
    let (worker, pm) = (ManagedSessionId::new(), ManagedSessionId::new());
    assert!(!registry.is_worker(&worker));
    assert!(registry.reserve_worker(worker));
    assert!(registry.is_worker(&worker));
    assert!(registry.take_worker_reservation(&worker));
    assert!(registry.is_worker(&worker), "taken, still a worker");
    assert!(!registry.is_worker(&pm), "never reserved");
}
