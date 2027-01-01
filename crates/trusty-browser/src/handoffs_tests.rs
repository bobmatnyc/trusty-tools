//! #14815: names, the kept codes, and the lease table around a transfer, without a browser.

use std::os::unix::fs::PermissionsExt;

use tokio::net::UnixStream;

use super::*;
use crate::broker::{Broker, BrokerOptions, Claim};
use crate::entropy::Monotonic;
use crate::pages_ops::renew;
use crate::pairing::Route;
use crate::panel_pages::{EXPIRED as EXPIRED_PAGE, Entry, LIFE_SECS, Pages};
use crate::peer_conn::Peer;
use crate::vault::MemoryKeyStore;

struct Clock(Mutex<f64>);

impl Monotonic for Clock {
    fn now(&self) -> f64 {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Clock {
    fn set(&self, now: f64) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = now;
    }
}

fn pin(handed: bool) -> Pin {
    Pin {
        row_id: "r1".into(),
        document: "D1".into(),
        url: "https://a.example.test/".into(),
        handed,
    }
}

fn claim(token: &str, deadline: f64) -> Claim {
    Claim {
        generation: "gen".into(),
        tab: 7,
        owner: "owner".into(),
        owner_session: 1,
        token: token.into(),
        deadline,
        busy: false,
        document: None,
        origin: None,
        indicator: false,
    }
}

/// A broker at lease time 1000 with the connected browser `gen`, and the lease `token` on tab 7.
async fn table(token: &str, handed: bool) -> (tempfile::TempDir, Broker, Arc<Clock>) {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).expect("chmod");
    let clock = Arc::new(Clock(Mutex::new(1000.0)));
    let mut options = BrokerOptions::new(dir.path(), Box::new(MemoryKeyStore::new()));
    options.lease_clock = clock.clone();
    let broker = Broker::start(options).expect("start");
    let core = broker.core();
    let route = Route {
        profile: "p".into(),
        email: "a@example.com".into(),
        workflow: None,
        url: None,
        account: None,
        browser_key: "k".into(),
        ticket: None,
    };
    let (ours, _) = UnixStream::pair().expect("pair");
    let (_, writer) = ours.into_split();
    let peer = Peer::new(writer, &route, "inc".into(), "gen".into());
    core.lock().peers.push(peer);
    core.lock().claims.push(claim(token, 1000.0 + TTL));
    core.pages.fix(token, pin(handed), &[]);
    (dir, broker, clock)
}

fn deadline(core: &Core) -> f64 {
    core.lock().claims[0].deadline
}

#[test]
fn a_session_name_is_one_short_plain_word() {
    let long = "x".repeat(MAX_NAME + 1);
    for (name, want) in [
        ("synthetic-helper", true),
        ("helper-7@1230", true),
        ("session/a.b:c+d_e", true),
        (&long[1..], true),
        (long.as_str(), false),
        ("", false),
        ("two words", false),
        ("a\nb", false),
        ("\u{202e}x", false),
        ("<b>", false),
    ] {
        assert_eq!(is_name(name), want, "{name:?}");
    }
}

#[test]
fn the_oldest_code_is_forgotten_first() {
    let offers = Offers::default();
    for i in 0..=KEPT {
        offers.keep(Offer {
            code: hash(&i.to_string()),
            to: "t".into(),
            from: "f".into(),
            session: 1,
            token: format!("page.{i}"),
            row_id: "r1".into(),
            profile: "p".into(),
            made: 0.0,
            spent: None,
        });
    }
    let all = offers.lock();
    assert_eq!(all.len(), KEPT);
    assert!(all.iter().all(|o| o.code != hash("0") && o.spent.is_none()));
}

/// The broker compares what the panel showed with these words, so they may not drift apart.
#[test]
fn the_sentence_is_the_one_the_panel_shows() {
    let panel = include_str!("../extension/architect_page.js");
    assert!(panel.contains(&format!("const RULE = \"{SENTENCE}\";")));
}

/// An op of the giver that was admitted before the transfer sends nothing after it.
#[tokio::test]
async fn a_command_of_the_giver_after_the_transfer_is_not_sent() {
    let (_dir, broker, _clock) = table("page.giver", false).await;
    let core = broker.core();
    assert!(begin(core, "gen", 7, &pin(false)).is_ok());
    assert!(core.lock().claims[0].busy, "the check marks the lease");
    // The lease has another holder on the same page.
    core.lock().claims[0] = claim("page.receiver", 1000.0 + HANDED_LEASE_IDLE_SECS);
    core.pages
        .fix("page.receiver", pin(true), &["page.receiver".into()]);
    let now = core.wall_clock.now();
    Pages::keep(&mut core.pages.entries(now), entry(now));
    let code = |r: Result<(), Refusal>| r.err().map(|e| e.code);
    let got = code(begin(core, "gen", 7, &pin(false)));
    assert_eq!(got.as_deref(), Some("StaleLease"));
    assert!(!core.lock().claims[0].busy);
    assert!(begin(core, "gen", 7, &pin(true)).is_ok());
    // And after the receiver let it go.
    core.lock().claims.clear();
    let got = code(begin(core, "gen", 7, &pin(false)));
    assert_eq!(got.as_deref(), Some("StaleLease"));
    // A lost browser connection is the command's own to name.
    core.lock().peers.clear();
    assert!(begin(core, "gen", 7, &pin(false)).is_ok());
    broker.close().await;
}

#[tokio::test]
async fn a_handed_over_lease_ends_after_its_idle_time() {
    for (handed, idle) in [(false, TTL), (true, HANDED_LEASE_IDLE_SECS)] {
        let (_dir, broker, clock) = table("page.x", handed).await;
        let core = broker.core();
        let now = core.wall_clock.now();
        Pages::keep(&mut core.pages.entries(now), entry(now));
        clock.set(1010.0);
        renew(core, "page.x");
        assert_eq!(deadline(core), 1010.0 + idle, "handed: {handed}");
        let live = |now: f64| core.lock().active("gen", 7, now).is_some();
        assert!(live(1010.0 + idle - 0.001), "handed: {handed}");
        assert!(!live(1010.0 + idle), "handed: {handed}");
        broker.close().await;
    }
    // A use does not shorten what an offer holds; the end of the link does.
    let (_dir, broker, _clock) = table("page.x", false).await;
    let core = broker.core();
    core.lock()
        .with_claim("page.x", |c| c.deadline = 1000.0 + CODE_VALID_SECS);
    renew(core, "page.x");
    assert_eq!(deadline(core), 1000.0 + CODE_VALID_SECS);
    let_go(core, "another-row");
    assert_eq!(deadline(core), 1000.0 + CODE_VALID_SECS);
    let_go(core, "r1");
    assert_eq!(deadline(core), 1000.0 + TTL);
    broker.close().await;
}

/// The message of [`pin`], sent at `sent` and handed over.
fn entry(sent: f64) -> Entry {
    Entry {
        row_id: "r1".into(),
        profile: "p".into(),
        incarnation: "inc".into(),
        owner: true,
        sent,
        told: true,
        page: None,
        opened_by: Some(1),
        handed: Some("synthetic-helper".into()),
        used: sent,
        ended: None,
        refused: None,
    }
}

/// A receiver that goes quiet: its lease expires, and the link ends with it.
#[tokio::test]
async fn an_expired_receiver_ends_the_link() {
    let (_dir, broker, clock) = table("page.x", true).await;
    let core = broker.core();
    let now = core.wall_clock.now();
    Pages::keep(&mut core.pages.entries(now), entry(now));
    let ended = || core.pages.entries(now)[0].ended;
    renew(core, "page.x");
    clock.set(1000.0 + HANDED_LEASE_IDLE_SECS - 0.001);
    settle(core);
    assert_eq!(ended(), None);
    clock.set(1000.0 + HANDED_LEASE_IDLE_SECS);
    settle(core);
    assert_eq!(ended(), Some(IDLE));
    assert!(core.lock().claims.is_empty(), "the tab is free");
    let named = core.pages.idled("page.x", now).map(|r| r.code);
    assert_eq!(named.as_deref(), Some(IDLE));
    broker.close().await;
}

/// Later messages push the handed-over one out of the queue: no use of its lease counts any more.
#[tokio::test]
async fn a_handed_over_lease_whose_message_was_dropped_is_refused() {
    let (_dir, broker, clock) = table("page.x", true).await;
    let core = broker.core();
    let now = core.wall_clock.now();
    Pages::keep(&mut core.pages.entries(now), entry(now));
    assert!(begin(core, "gen", 7, &pin(true)).is_ok());
    let held = 1000.0 + HANDED_LEASE_IDLE_SECS;
    assert_eq!(deadline(core), held);
    // More messages than the queue keeps.
    for i in 0..1000 {
        let later = Entry {
            row_id: format!("later-{i}"),
            ..entry(now)
        };
        Pages::keep(&mut core.pages.entries(now), later);
    }
    assert!(core.pages.entries(now).iter().all(|e| e.row_id != "r1"));
    clock.set(1010.0);
    renew(core, "page.x");
    assert_eq!(deadline(core), held, "renew");
    let got = begin(core, "gen", 7, &pin(true)).err().map(|e| e.code);
    assert_eq!(got.as_deref(), Some(LINK_LOST));
    assert_eq!(deadline(core), held, "begin");
    broker.close().await;
}

/// A receiver in use to the last minute: the 30 minutes from the send end its work, not the idle time.
#[tokio::test]
async fn the_thirty_minutes_end_before_the_idle_time() {
    let (_dir, broker, clock) = table("page.x", true).await;
    let core = broker.core();
    // Ten seconds before the end, on both clocks.
    let now = core.wall_clock.now();
    let sent = now + 10.0 - LIFE_SECS;
    let used = Entry {
        used: now,
        ..entry(sent)
    };
    Pages::keep(&mut core.pages.entries(now), used);
    clock.set(1000.0 + LIFE_SECS - 10.0);
    renew(core, "page.x");
    let read = Json::object([("op", Json::from("page_read"))]);
    let admit = |past: f64| {
        let admitted = core.pages.admit("page.x", 7, &read, sent + past);
        admitted.map(|pin| pin.is_some()).map_err(|e| e.code)
    };
    assert_eq!(admit(LIFE_SECS - 5.0), Ok(true));
    assert!(deadline(core) > 1000.0 + LIFE_SECS, "the idle time goes on");
    assert_eq!(admit(LIFE_SECS), Err(EXPIRED_PAGE.into()));
    // A use at the very end does not bring the page back.
    renew(core, "page.x");
    assert_eq!(admit(LIFE_SECS), Err(EXPIRED_PAGE.into()));
    broker.close().await;
}
