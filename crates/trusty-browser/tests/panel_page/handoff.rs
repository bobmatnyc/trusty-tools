//! #14815: the lease on an attached page passes, once, to one named session.
//!
//! The injected process table names one caller for every connection, so a test
//! says who calls with [`Rig::caller`] before the call.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::net::UnixStream;

use super::allowed;
use crate::dom::{MARKUP, page};
use crate::env::*;

pub(crate) const HELPER: &str = "synthetic-helper";

/// The Architect with its lease on an attached page, and a helper's connection.
pub(crate) struct Case {
    pub(crate) rig: Rig,
    pub(crate) row: String,
    pub(crate) lead: UnixStream,
    pub(crate) helper: UnixStream,
    pub(crate) lease: Value,
    /// Whether the last accept ended the held `page_dom` read.
    pub(crate) stopped: bool,
}

pub(crate) fn read(lease: &Value) -> Value {
    json!({"op": "page_read", "lease": lease})
}

pub(crate) fn page_read() -> Value {
    json!({"document": DOCUMENT, "origin": ORIGIN, "url": URL, "title": TITLE,
           "text": "", "elements": [], "truncated": false})
}

impl Case {
    pub(crate) async fn new() -> Case {
        let mut rig = Rig::new().await;
        let row = rig.attach_page("help with this").await;
        let mut lead = rig.agent().await;
        let (got, _) = rig.open(&mut lead, &row).await;
        let helper = rig.agent().await;
        let lease = got["lease"].clone();
        Case {
            rig,
            row,
            lead,
            helper,
            lease,
            stopped: false,
        }
    }

    /// The Architect attaches and opens a new message's page.
    pub(crate) async fn again(&mut self, text: &str) {
        self.rig.caller(LEAD);
        self.row = self.rig.attach_page(text).await;
        let (got, _) = self.rig.open(&mut self.lead, &self.row).await;
        assert_eq!(got["ok"], json!(true), "{got}");
        self.lease = got["lease"].clone();
    }

    /// The Architect's offer to `to`, and the caller is the helper afterwards.
    pub(crate) async fn offer(&mut self, to: &str) -> Value {
        self.rig.caller(LEAD);
        let ask = json!({"op": "handoff", "lease": self.lease, "to": to});
        let got = call(&mut self.lead, &ask).await;
        self.rig.caller(HELPER);
        got
    }

    pub(crate) async fn code(&mut self) -> Value {
        let got = self.offer(HELPER).await;
        assert_eq!(got["ok"], json!(true), "{got}");
        got["code"].clone()
    }

    /// An accept that is answered without the browser.
    pub(crate) async fn refused(&mut self, code: &Value) -> Value {
        call(&mut self.helper, &accept(code)).await
    }

    /// An accept whose probe the browser answers.
    pub(crate) async fn accept(&mut self, code: &Value) -> (Value, Value) {
        send(&mut self.helper, &accept(code)).await;
        let probe = self.rig.answer(&probed()).await;
        let got;
        (got, self.stopped) = self.rig.settled(&mut self.helper).await;
        (got, probe)
    }

    /// The Architect's lease works: its read reaches the browser.
    pub(crate) async fn assert_lead_holds(&mut self) {
        send(&mut self.lead, &read(&self.lease)).await;
        self.rig.answer(&page_read()).await;
        let got = recv(&mut self.lead).await;
        assert_eq!(got["ok"], json!(true), "{got}");
    }

    /// The Architect's lease is unknown, and neither session gets it back.
    pub(crate) async fn assert_lead_lost(&mut self) {
        let got = call(&mut self.lead, &read(&self.lease)).await;
        assert_eq!(got["error"], json!("StaleLease"), "{got}");
    }

    /// Waits until the broker noted `n` closed agent connections.
    pub(crate) async fn detached(&self, n: usize) {
        for _ in 0..200 {
            if self.rig.audit().matches(r#""event":"detach""#).count() >= n {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the connection was not noted as closed");
    }
}

pub(crate) fn accept(code: &Value) -> Value {
    json!({"op": "accept_handoff", "code": code})
}

/// One transfer, and who can do what after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_named_session_takes_the_lease_once() {
    let mut case = Case::new().await;
    let code = case.code().await;
    // Until it is taken the Architect works on.
    case.assert_lead_holds().await;
    let (got, probe) = case.accept(&code).await;
    assert_eq!(got["ok"], json!(true), "{got}");
    assert_eq!(probe["op"], json!("page_tab"));
    assert_eq!(probe["pin"], json!({"document": DOCUMENT, "url": URL}));
    assert_eq!(got["from"], json!(LEAD));
    assert_eq!(
        got["untrusted_page_output"],
        json!({"origin": ORIGIN, "url": URL, "title": TITLE})
    );
    assert!(got["notice"].is_string(), "{got}");
    assert_ne!(got["lease"], case.lease);
    // The giver: neither its lease nor the message opens the page again.
    case.assert_lead_lost().await;
    case.rig.caller(LEAD);
    let again = case.rig.ask(&mut case.lead, &case.row).await;
    assert_eq!(again["error"], json!("PageHandedOver"), "{again}");
    assert_eq!(again["session"], json!(HELPER), "{again}");
    // A third session, and a second accept of the right one.
    let mut third = case.rig.agent().await;
    let select = json!({"op": "select", "tab": TAB});
    assert_eq!(
        call(&mut third, &select).await["error"],
        json!("TabClaimed")
    );
    assert_eq!(
        call(&mut third, &read(&got["lease"])).await["error"],
        json!("StaleLease")
    );
    case.rig.caller(HELPER);
    assert_eq!(case.refused(&code).await["error"], json!("HandoffUsed"));
    assert_eq!(
        call(&mut third, &accept(&code)).await["error"],
        json!("HandoffUsed")
    );
    // The receiver cannot hand it on, nor open the message itself.
    let on = json!({"op": "handoff", "lease": got["lease"], "to": "synthetic-third"});
    let on = call(&mut case.helper, &on).await;
    assert_eq!(on["error"], json!("PageHandedOver"), "{on}");
    let own = case.rig.ask(&mut case.helper, &case.row).await;
    assert_eq!(own["error"], json!("NotArchitect"), "{own}");
    case.rig.broker.close().await;
}

/// Each refusal by its name; none of them costs the Architect its lease.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wrong_session_and_a_wrong_or_old_code_are_refused_by_name() {
    let mut case = Case::new().await;
    let code = case.code().await;
    for name in ["synthetic-worker", "synthetic-helper2", LEAD] {
        case.rig.caller(name);
        let got = case.refused(&code).await;
        assert_eq!(got["error"], json!("NotNamedSession"), "{name}: {got}");
    }
    case.rig.caller(HELPER);
    let wrong = json!("A".repeat(32));
    let got = case.refused(&wrong).await;
    assert_eq!(got["error"], json!("HandoffUnknown"), "{got}");
    assert!(got["next"].is_string(), "{got}");
    for bad in [json!(""), json!(7), json!(null)] {
        let got = case.refused(&bad).await;
        assert_eq!(got["error"], json!("InvalidRequest"), "{got}");
    }
    case.rig.pass(301.0);
    assert_eq!(case.refused(&code).await["error"], json!("HandoffExpired"));
    case.assert_lead_holds().await;
    // The wrong tries used up nothing: a code in time works.
    let code = case.code().await;
    let (got, _) = case.accept(&code).await;
    assert_eq!(got["ok"], json!(true), "{got}");
    let log = case.rig.audit();
    for name in ["NotNamedSession", "HandoffUnknown", "HandoffExpired"] {
        let line = format!(r#""op":"accept_handoff","outcome":"{name}""#);
        assert!(log.contains(&line), "{name} is not in the audit log");
    }
    case.rig.broker.close().await;
}

/// What cannot be offered, and to whom.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_offer_is_refused_by_name() {
    let mut case = Case::new().await;
    for to in ["", "two words", "a\nb", "\u{202e}x", &"x".repeat(65)] {
        let got = case.offer(to).await;
        assert_eq!(got["error"], json!("InvalidRequest"), "{to:?}: {got}");
    }
    assert_eq!(case.offer(LEAD).await["error"], json!("HandoffToSelf"));
    case.rig.caller(LEAD);
    let foreign = json!({"op": "handoff", "lease": case.lease, "to": HELPER});
    let got = call(&mut case.helper, &foreign).await;
    assert_eq!(got["error"], json!("StaleLease"), "{got}");
    let release = json!({"op": "release", "lease": case.lease});
    assert_eq!(call(&mut case.lead, &release).await["ok"], json!(true));
    case.lease = case.rig.select(&mut case.lead).await["lease"].clone();
    let got = case.offer(HELPER).await;
    assert_eq!(got["error"], json!("NotAttachedPage"), "{got}");
    case.rig.broker.close().await;
}

/// A lease has one open code: the last.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_code_ends_the_earlier_one() {
    let mut case = Case::new().await;
    let first = case.code().await;
    let second = case.code().await;
    assert_ne!(first, second);
    assert_eq!(
        case.refused(&first).await["error"],
        json!("HandoffReplaced")
    );
    let (got, _) = case.accept(&second).await;
    assert_eq!(got["ok"], json!(true), "{got}");
    case.rig.broker.close().await;
}

/// The receiver stays on the document and the address, with the same tools as the giver.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn same_origin_navigation_is_refused_for_the_receiver() {
    let mut case = Case::new().await;
    let code = case.code().await;
    let (got, _) = case.accept(&code).await;
    let lease = &got["lease"];
    let inside = format!("{ORIGIN}/another/page");
    let leaves = [
        json!({"op": "page_navigate", "url": inside, "request_id": "n1"}),
        json!({"op": "page_back", "request_id": "n2"}),
        json!({"op": "page_forward", "request_id": "n3"}),
        json!({"op": "page_reload", "request_id": "n4"}),
        json!({"op": "switch"}),
        json!({"op": "page_downloads"}),
        json!({"op": "page_emulate", "javascript": false, "color_scheme": null, "width": 0, "height": 0}),
    ];
    for mut ask in leaves {
        ask["lease"] = lease.clone();
        let refused = call(&mut case.helper, &ask).await;
        assert_eq!(
            refused["error"],
            json!("NotAllowedOnAttachedPage"),
            "{ask}: {refused}"
        );
    }
    // Every allowed op names the document and the address to the browser.
    for ask in allowed(lease) {
        send(&mut case.helper, &ask).await;
        let cmd = case.rig.refuse("StaleElement").await;
        assert_eq!(
            cmd["pin"],
            json!({"document": DOCUMENT, "url": URL}),
            "{ask}"
        );
        let reply = recv(&mut case.helper).await;
        assert_eq!(reply["error"], json!("StaleElement"), "{ask}");
        assert!(reply["notice"].is_string(), "{ask}: {reply}");
    }
    // A route change of the same document: refused, and every later op too.
    let click = json!({"op": "page_click", "lease": lease, "ref": "1.0", "request_id": "c"});
    send(&mut case.helper, &click).await;
    case.rig.refuse("DocumentChanged").await;
    let first = recv(&mut case.helper).await;
    assert_eq!(first["error"], json!("DocumentChanged"), "{first}");
    for (i, mut ask) in allowed(lease).into_iter().enumerate() {
        if ask.get("request_id").is_some() {
            ask["request_id"] = json!(format!("later-{i}"));
        }
        let later = call(&mut case.helper, &ask).await;
        assert_eq!(later["error"], json!("DocumentChanged"), "{ask}: {later}");
    }
    case.rig.broker.close().await;
}

/// A changed page, a closed tab and the owner's Cancel refuse the accept and end the link for both.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_page_that_is_gone_is_not_handed_over() {
    let mut case = Case::new().await;
    for name in ["DocumentChanged", "TabNotFound", "UserCancelled"] {
        let code = case.code().await;
        send(&mut case.helper, &accept(&code)).await;
        case.rig.refuse(name).await;
        let got = recv(&mut case.helper).await;
        assert_eq!(got["error"], json!(name), "{got}");
        assert!(
            got.get("lease").is_none() && got["next"].is_string(),
            "{got}"
        );
        assert_eq!(case.refused(&code).await["error"], json!(name));
        let own = call(&mut case.lead, &read(&case.lease)).await;
        assert_eq!(own["error"], json!(name), "{own}");
        assert_eq!(case.rig.state_of(&case.row).await, json!(["ended", name]));
        case.again(name).await;
    }
    // Access the owner can give again costs nothing.
    let code = case.code().await;
    send(&mut case.helper, &accept(&code)).await;
    case.rig.refuse("PermissionNeeded").await;
    let got = recv(&mut case.helper).await;
    assert_eq!(got["error"], json!("PermissionNeeded"), "{got}");
    case.assert_lead_holds().await;
    // A browser that answers for another document is not believed.
    send(&mut case.helper, &accept(&code)).await;
    let mut other = probed();
    other["document"] = json!("OTHERDOCUMENT");
    case.rig.answer(&other).await;
    let got = recv(&mut case.helper).await;
    assert_eq!(got["error"], json!("DocumentChanged"), "{got}");
    assert!(got.get("lease").is_none(), "{got}");
    case.rig.broker.close().await;
}

/// `page_dom` goes with the lease: the receiver reads the same document whole, the giver no more,
/// and an ordinary lease never does (#14814).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_full_dom_goes_with_the_lease() {
    let mut case = Case::new().await;
    let dom =
        |lease: &Value, cursor: &Value| json!({"op": "page_dom", "lease": lease, "cursor": cursor});
    // The Architect reads the first part and then passes the page on.
    send(&mut case.lead, &dom(&case.lease, &json!(null))).await;
    case.rig.answer(&page(0)).await;
    let first = recv(&mut case.lead).await;
    assert_eq!(first["html"], json!(MARKUP), "{first}");
    let code = case.code().await;
    let (got, _) = case.accept(&code).await;
    assert_eq!(got["ok"], json!(true), "{got}");
    // The giver gets neither the next part nor a new read.
    for cursor in [&first["next_cursor"], &json!(null)] {
        let refused = call(&mut case.lead, &dom(&case.lease, cursor)).await;
        assert_eq!(refused["error"], json!("StaleLease"), "{refused}");
        assert!(refused.get("html").is_none(), "{refused}");
    }
    // The next command the browser gets is the receiver's, for the attached document and address.
    let mut cursor = json!(null);
    for part in 0..2 {
        send(&mut case.helper, &dom(&got["lease"], &cursor)).await;
        let cmd = case.rig.answer(&page(part)).await;
        assert_eq!(cmd["op"], json!("page_dom"), "{cmd}");
        assert_eq!(cmd["document"], json!(DOCUMENT), "{cmd}");
        assert_eq!(cmd["pin"], json!({"document": DOCUMENT, "url": URL}));
        assert_eq!(cmd["cursor"], cursor, "{cmd}");
        let reply = recv(&mut case.helper).await;
        assert_eq!(reply["html"], json!(MARKUP), "{reply}");
        assert_eq!(reply["complete"], json!(part == 1), "{reply}");
        cursor = reply["next_cursor"].clone();
    }
    // The same session on the same tab with a lease it took itself.
    let release = json!({"op": "release", "lease": got["lease"]});
    assert_eq!(call(&mut case.helper, &release).await["ok"], json!(true));
    let plain = case.rig.select(&mut case.helper).await;
    let refused = call(&mut case.helper, &dom(&plain["lease"], &json!(null))).await;
    assert_eq!(refused["error"], json!("AttachedPageOnly"), "{refused}");
    case.rig.broker.close().await;
}

/// The Cancel of the owner ends the receiver's work as it ends the Architect's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_ends_the_receivers_work() {
    let mut case = Case::new().await;
    let code = case.code().await;
    let (got, _) = case.accept(&code).await;
    let ask = json!({"op": "page_click", "lease": got["lease"], "ref": "1.0", "request_id": "c"});
    send(&mut case.helper, &ask).await;
    let how = json!({"reason": "user_cancelled", "site": "cancel"});
    case.rig.refuse_with("OutcomeUnknown", how).await;
    let first = recv(&mut case.helper).await;
    assert_eq!(first["reason"], json!("user_cancelled"), "{first}");
    let later = call(&mut case.helper, &read(&got["lease"])).await;
    assert_eq!(later["error"], json!("UserCancelled"), "{later}");
    assert_eq!(
        case.rig.state_of(&case.row).await,
        json!(["ended", "UserCancelled"])
    );
    case.rig.broker.close().await;
}

/// The 30 minutes run from the owner's send, whoever holds the lease.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_handoff_does_not_extend_the_thirty_minutes() {
    let mut case = Case::new().await;
    case.rig.pass(1700.0);
    let code = case.code().await;
    let (got, _) = case.accept(&code).await;
    assert_eq!(got["ok"], json!(true), "{got}");
    case.rig.pass(101.0);
    let late = call(&mut case.helper, &read(&got["lease"])).await;
    assert_eq!(late["error"], json!("PageExpired"), "{late}");
    case.rig.broker.close().await;
}

/// The link ends while the browser answers the accept: nobody gets a lease of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_link_that_ends_during_the_accept_gives_no_lease() {
    let mut case = Case::new().await;
    case.rig.pass(1700.0);
    let code = case.code().await;
    send(&mut case.helper, &accept(&code)).await;
    let cmd = recv(&mut case.rig.port).await;
    case.rig.pass(101.0);
    let reply = json!({"id": cmd["id"], "ok": true, "email": cmd["email"],
                       "result": probed(), "tab": cmd["tab"]});
    send(&mut case.rig.port, &reply).await;
    let got = recv(&mut case.helper).await;
    assert_eq!(got["error"], json!("PageExpired"), "{got}");
    assert!(got.get("lease").is_none(), "{got}");
    let own = call(&mut case.lead, &read(&case.lease)).await;
    assert_eq!(own["error"], json!("PageExpired"), "{own}");
    case.rig.broker.close().await;
}

/// The Architect's own op runs: the lease does not move under it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lease_in_use_is_not_handed_over() {
    let mut case = Case::new().await;
    let code = case.code().await;
    send(&mut case.lead, &read(&case.lease)).await;
    let cmd = recv(&mut case.rig.port).await;
    let busy = case.refused(&code).await;
    assert_eq!(busy["error"], json!("HandoffBusy"), "{busy}");
    let done = |cmd: &Value, result: Value| {
        json!({"id": cmd["id"], "ok": true, "email": cmd["email"],
               "result": result, "tab": cmd["tab"]})
    };
    send(&mut case.rig.port, &done(&cmd, page_read())).await;
    assert_eq!(recv(&mut case.lead).await["ok"], json!(true));
    // The same while the browser answers the accept.
    send(&mut case.helper, &accept(&code)).await;
    let probe = recv(&mut case.rig.port).await;
    send(&mut case.lead, &read(&case.lease)).await;
    let cmd = recv(&mut case.rig.port).await;
    send(&mut case.rig.port, &done(&probe, probed())).await;
    let busy = recv(&mut case.helper).await;
    assert_eq!(busy["error"], json!("HandoffBusy"), "{busy}");
    send(&mut case.rig.port, &done(&cmd, page_read())).await;
    assert_eq!(recv(&mut case.lead).await["ok"], json!(true));
    let (got, _) = case.accept(&code).await;
    assert_eq!(got["ok"], json!(true), "{got}");
    case.assert_lead_lost().await;
    case.rig.broker.close().await;
}

/// Two accepts at once: one lease.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_accepts_at_once_give_one_lease() {
    let mut case = Case::new().await;
    let code = case.code().await;
    let mut twin = case.rig.agent().await;
    send(&mut case.helper, &accept(&code)).await;
    let one = recv(&mut case.rig.port).await;
    send(&mut twin, &accept(&code)).await;
    let two = recv(&mut case.rig.port).await;
    for cmd in [one, two] {
        let reply = json!({"id": cmd["id"], "ok": true, "email": cmd["email"],
                           "result": probed(), "tab": cmd["tab"]});
        send(&mut case.rig.port, &reply).await;
    }
    let (first, _) = case.rig.settled(&mut case.helper).await;
    let replies = [first, case.rig.settled(&mut twin).await.0];
    let won = replies.iter().filter(|r| r["ok"] == json!(true)).count();
    let used = replies
        .iter()
        .filter(|r| r["error"] == json!("HandoffUsed"))
        .count();
    assert_eq!((won, used), (1, 1), "{replies:?}");
    case.rig.broker.close().await;
}

/// The giver leaves or releases: its code gives nothing, and the tab is free.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_giver_that_is_gone_hands_nothing_over() {
    let mut case = Case::new().await;
    let code = case.code().await;
    let release = json!({"op": "release", "lease": case.lease});
    assert_eq!(call(&mut case.lead, &release).await["ok"], json!(true));
    let got = case.refused(&code).await;
    assert_eq!(got["error"], json!("HandoffLeaseEnded"), "{got}");
    case.again("second").await;
    let code = case.code().await;
    case.lead = case.rig.agent().await; // The old connection closes.
    case.detached(1).await;
    let got = case.refused(&code).await;
    assert_eq!(got["error"], json!("HandoffGiverGone"), "{got}");
    case.rig.select(&mut case.helper).await;
    case.rig.broker.close().await;
}

/// The panel names the holder, and says when it has the page no more.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_panel_follows_who_holds_the_page() {
    let mut case = Case::new().await;
    let line = |row: &str, state: &str, error: Value, session: Option<&str>| {
        let mut line = json!({"row_id": row, "state": state, "error": error});
        if let Some(name) = session {
            line["session"] = json!(name);
        }
        json!([line])
    };
    let code = case.code().await;
    // An offer changes nothing for the owner: the Architect still has the page.
    let opened = line(&case.row, "opened", json!(null), None);
    assert_eq!(case.rig.pages().await, opened);
    let (got, _) = case.accept(&code).await;
    assert_eq!(got["ok"], json!(true), "{got}");
    let handed = line(&case.row, "handed", json!(null), Some(HELPER));
    assert_eq!(case.rig.pages().await, handed);
    // The receiver disconnects.
    case.helper = case.rig.agent().await;
    case.detached(1).await;
    let over = line(&case.row, "ended", json!("HandoffEnded"), Some(HELPER));
    assert_eq!(case.rig.pages().await, over);
    // Its new connection and the Architect get nothing; the tab is free.
    assert_eq!(case.refused(&code).await["error"], json!("HandoffUsed"));
    assert_eq!(
        call(&mut case.helper, &read(&got["lease"])).await["error"],
        json!("StaleLease")
    );
    case.rig.caller(LEAD);
    let own = case.rig.ask(&mut case.lead, &case.row).await;
    assert_eq!(own["error"], json!("HandoffEnded"), "{own}");
    case.rig.select(&mut case.helper).await;
    case.rig.broker.close().await;
}

/// A new browser connection, a new browser run and a new broker each end the code by name.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_ends_a_code() {
    let mut case = Case::new().await;
    let code = case.code().await;
    case.rig.reconnect("inc-1").await;
    let got = case.refused(&code).await;
    assert_eq!(got["error"], json!("HandoffLeaseEnded"), "{got}");
    case.again("second").await;
    let code = case.code().await;
    case.rig.reconnect("inc-2").await;
    case.rig.grant().await;
    case.helper = case.rig.agent().await;
    let got = case.refused(&code).await;
    assert_eq!(got["error"], json!("BrowserRestarted"), "{got}");
    case.rig.broker.close().await;
    // The same browser run with a new broker; another run would send its `grant_end` first.
    let mut case = Case::new().await;
    let code = case.code().await;
    let mut rig = case.rig.restart_broker().await;
    let mut helper = rig.agent().await;
    let got = call(&mut helper, &accept(&code)).await;
    assert_eq!(got["error"], json!("HandoffUnknown"), "{got}");
    assert_eq!(rig.pages().await, json!([]));
    rig.broker.close().await;
}

/// Without its audit line nothing moves: the giver keeps the lease.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unwritten_audit_line_hands_nothing_over() {
    let mut case = Case::new().await;
    let code = case.code().await;
    let log = case.rig.state.path().join("audit.jsonl");
    let mode = |m| fs::set_permissions(&log, fs::Permissions::from_mode(m)).expect("chmod");
    send(&mut case.helper, &accept(&code)).await;
    let cmd = recv(&mut case.rig.port).await;
    mode(0o644); // The broker refuses a log that others can read.
    let reply = json!({"id": cmd["id"], "ok": true, "email": cmd["email"],
                       "result": probed(), "tab": cmd["tab"]});
    send(&mut case.rig.port, &reply).await;
    let got = recv(&mut case.helper).await;
    assert_eq!(got["error"], json!("AuditUnavailable"), "{got}");
    mode(0o600);
    case.assert_lead_holds().await;
    let (got, _) = case.accept(&code).await;
    assert_eq!(got["ok"], json!(true), "the code is not used up: {got}");
    case.rig.broker.close().await;
}

/// The audit log names both sessions; no file has the code, the lease or the page.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_audit_names_both_sessions_and_no_file_has_the_code() {
    let mut case = Case::new().await;
    let code = case.code().await;
    let (got, _) = case.accept(&code).await;
    send(&mut case.helper, &read(&got["lease"])).await;
    case.rig.answer(&page_read()).await;
    assert_eq!(recv(&mut case.helper).await["ok"], json!(true));
    let log = case.rig.audit();
    let lines: Vec<Value> = log
        .lines()
        .map(|l| serde_json::from_str(l).expect("json"))
        .filter(|l: &Value| l["event"] == json!("handoff"))
        .collect();
    let outcomes: Vec<_> = lines.iter().map(|l| l["outcome"].clone()).collect();
    assert_eq!(outcomes, [json!("offered"), json!("accepted")]);
    for line in &lines {
        assert_eq!(line["from_session"], json!(LEAD), "{line}");
        assert_eq!(line["to_session"], json!(HELPER), "{line}");
        assert_eq!(line["tab"], json!(TAB), "{line}");
    }
    let secrets = [&code, &got["lease"], &case.lease].map(|v| v.as_str().expect("text").to_owned());
    for dir in [case.rig.state.path(), case.rig.inbox.path()] {
        for entry in fs::read_dir(dir).expect("dir") {
            let path = entry.expect("entry").path();
            let Ok(bytes) = fs::read(&path) else { continue };
            let text = String::from_utf8_lossy(&bytes);
            let page = ["zz-secret", "a.example.test", "Synthetic title", DOCUMENT];
            for marker in secrets.iter().map(String::as_str).chain(page) {
                assert!(!text.contains(marker), "{marker} in {}", path.display());
            }
        }
    }
    case.rig.broker.close().await;
}

/// The session check on real processes: only the MCP server of the named session takes the lease.
#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_mcp_server_of_the_named_session_takes_the_lease() {
    let mut rig = Rig::live().await;
    let row = rig.attach_page("real").await;
    let body = |line: &str| -> Value {
        let line: Value = serde_json::from_str(line).expect("json");
        line["result"]["structuredContent"].clone()
    };
    let mut lead = Mcp::start(&mut rig, LEAD).await;
    let args = json!({"row_id": row});
    let opened = lead.call(&mut rig, "browser_panel_page", args, true).await;
    let args = json!({"lease": body(&opened)["lease"], "to": HELPER});
    let offered = lead.call(&mut rig, "browser_handoff", args, false).await;
    let code = json!({"code": body(&offered)["code"]});
    let tool = "browser_accept_handoff";
    let mut wrong = Mcp::start(&mut rig, "synthetic-worker").await;
    let refused = wrong.call(&mut rig, tool, code.clone(), false).await;
    assert!(refused.contains("NotNamedSession"), "{refused}");
    wrong.end().await;
    let mut helper = Mcp::start(&mut rig, HELPER).await;
    let taken = helper.call(&mut rig, tool, code, true).await;
    assert_eq!(body(&taken)["from"], json!(LEAD), "{taken}");
    helper.end().await;
    lead.end().await;
    rig.broker.close().await;
}
