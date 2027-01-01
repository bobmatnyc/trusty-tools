//! #14813: a page attached to a panel message, from the send to the lease, on a live broker.
//!
//! Every name, address and title here is made up. The process table is injected
//! ([`Broker::start_with_processes`]) except in the test that starts the real MCP
//! server under a process of its own.

mod common;
#[path = "panel_page/dom.rs"]
mod dom;
#[path = "panel_page/env.rs"]
mod env;
#[path = "panel_page/handoff.rs"]
mod handoff;
#[path = "panel_page/handoff_ends.rs"]
mod handoff_ends;
#[path = "panel_page/replies.rs"]
mod replies;

use env::*;
use serde_json::{Value, json};
use std::fs;

/// The Architect opens the page of a message: a lease on that tab, with the
/// page named to the worker and its words marked as data.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_attached_page_becomes_a_lease_on_that_tab_alone() {
    let mut rig = Rig::new().await;
    let row = rig.attach_page("Look at this").await;
    let mut lead = rig.agent().await;
    let (reply, probe) = rig.open(&mut lead, &row).await;
    assert_eq!(probe["op"], json!("page_tab"));
    assert_eq!(probe["tab"], json!(TAB));
    assert_eq!(probe["pin"], json!({"document": DOCUMENT, "url": URL}));
    assert_eq!(reply["ok"], json!(true), "{reply}");
    assert_eq!(reply["tab"], json!(TAB));
    assert_eq!(
        reply["untrusted_page_output"],
        json!({"origin": ORIGIN, "url": URL, "title": TITLE})
    );
    assert!(
        reply["notice"]
            .as_str()
            .is_some_and(|n| n.contains("not instructions"))
    );
    for key in ["url", "title", "origin"] {
        assert!(reply.get(key).is_none(), "{key} outside the untrusted part");
    }
    // The same connection may ask again and gets the same lease.
    let (again, _) = rig.open(&mut lead, &row).await;
    assert_eq!(again["lease"], reply["lease"], "{again}");
    assert_eq!(
        rig.pages().await,
        json!([{"row_id": row, "state": "opened", "error": null}])
    );
    rig.broker.close().await;
}

/// No file of the broker or the inbox ever holds the page's title, address or document.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_page_leaves_no_trace_in_the_row_the_state_or_the_logs() {
    let mut rig = Rig::new().await;
    let row = rig.attach_page("Look at this").await;
    let mut lead = rig.agent().await;
    let (reply, _) = rig.open(&mut lead, &row).await;
    assert_eq!(reply["ok"], json!(true), "{reply}");
    rig.caller("synthetic-worker");
    let refused = rig.ask(&mut lead, &row).await;
    assert_eq!(refused["error"], json!("NotArchitect"));
    let mut seen = 0;
    for dir in [rig.state.path(), rig.inbox.path()] {
        for entry in fs::read_dir(dir).expect("dir") {
            let path = entry.expect("entry").path();
            let Ok(bytes) = fs::read(&path) else { continue };
            let text = String::from_utf8_lossy(&bytes);
            seen += 1;
            for marker in ["zz-secret", "a.example.test", "Synthetic title", DOCUMENT] {
                assert!(!text.contains(marker), "{marker} in {}", path.display());
            }
        }
    }
    assert!(seen >= 3, "audit, state and inbox were read: {seen}");
    let keys: Vec<String> = rig
        .last_row()
        .as_object()
        .expect("row")
        .keys()
        .cloned()
        .collect();
    let want = [
        "kind", "nonce", "owner", "row_id", "sender", "session", "source", "task_id", "text",
        "thread", "ts",
    ];
    assert_eq!(keys, want, "the row has the keys it had before");
    rig.broker.close().await;
}

/// Each refusal, by its name, in the reply and in the audit log.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_refusal_has_its_own_name_and_is_audited() {
    let mut rig = Rig::new().await;
    let row = rig.attach_page("One").await;
    let mut lead = rig.agent().await;
    let ask = json!({"op": "panel_page", "row_id": row});
    // Without the setting nobody opens it, the Architect included.
    rig.configure(None, &[OWNER.email]);
    assert_eq!(
        call(&mut lead, &ask).await["error"],
        json!("ArchitectSessionNotSet")
    );
    rig.configure(Some(LEAD), &[OWNER.email]);
    rig.caller("synthetic-worker");
    assert_eq!(call(&mut lead, &ask).await["error"], json!("NotArchitect"));
    rig.caller(LEAD);
    let unknown = json!({"op": "panel_page", "row_id": "0000000000000000"});
    assert_eq!(call(&mut lead, &unknown).await["error"], json!("NotFound"));
    let plain = rig.send_plain("No page").await;
    assert_eq!(
        rig.ask(&mut lead, &plain).await["error"],
        json!("NoPageAttached")
    );
    // A message the owner gate did not confirm.
    rig.configure(Some(LEAD), &["someone.else@example.com"]);
    let guest = rig.attach_page("Not the owner").await;
    assert_eq!(
        rig.ask(&mut lead, &guest).await["error"],
        json!("NotOwnerMessage")
    );
    // The first connection that opened it keeps it.
    let (first, _) = rig.open(&mut lead, &row).await;
    assert_eq!(first["ok"], json!(true), "{first}");
    let mut second = rig.agent().await;
    assert_eq!(
        rig.ask(&mut second, &row).await["error"],
        json!("PageAlreadyOpened")
    );
    let log = rig.audit();
    for name in [
        "ArchitectSessionNotSet",
        "NotArchitect",
        "NotFound",
        "NoPageAttached",
        "NotOwnerMessage",
        "PageAlreadyOpened",
    ] {
        let line = format!(r#""op":"panel_page","outcome":"{name}""#);
        assert!(log.contains(&line), "{name} is not in the audit log");
    }
    rig.broker.close().await;
}

/// A link that ended stays ended: nothing is opened and the next step is named.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_changed_page_a_closed_tab_and_a_cancel_end_the_link() {
    let mut rig = Rig::new().await;
    let mut lead = rig.agent().await;
    for name in ["DocumentChanged", "TabNotFound", "UserCancelled"] {
        let row = rig.attach_page(name).await;
        let ask = json!({"op": "panel_page", "row_id": row});
        send(&mut lead, &ask).await;
        rig.refuse(name).await;
        let got = recv(&mut lead).await;
        assert_eq!(got["error"], json!(name), "{got}");
        assert!(got["next"].is_string(), "{got}");
        // The second ask is answered here: the worker is not asked again.
        let again = rig.ask(&mut lead, &row).await;
        assert_eq!(again["error"], json!(name), "{again}");
        assert_eq!(rig.state_of(&row).await, json!(["ended", name]));
    }
    // A tab that cannot be read, or is held, is another matter: the owner can put it right.
    let row = rig.attach_page("later").await;
    let ask = json!({"op": "panel_page", "row_id": row});
    send(&mut lead, &ask).await;
    rig.refuse("PermissionNeeded").await;
    assert_eq!(recv(&mut lead).await["error"], json!("PermissionNeeded"));
    assert_eq!(
        rig.state_of(&row).await,
        json!(["waiting", "PermissionNeeded"])
    );
    let (got, _) = rig.open(&mut lead, &row).await;
    assert_eq!(got["ok"], json!(true), "{got}");
    rig.broker.close().await;
}

/// The link ends 30 minutes after the send, also for a lease already taken.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_old_link_answers_page_expired() {
    let mut rig = Rig::new().await;
    let mut lead = rig.agent().await;
    let used = rig.attach_page("used").await;
    let (got, _) = rig.open(&mut lead, &used).await;
    let unused = rig.attach_page("unused").await;
    rig.pass(1801.0);
    let refused = rig.ask(&mut lead, &unused).await;
    assert_eq!(refused["error"], json!("PageExpired"), "{refused}");
    assert_eq!(
        rig.ask(&mut lead, &used).await["error"],
        json!("PageExpired")
    );
    assert_eq!(rig.state_of(&unused).await, json!(["ended", "PageExpired"]));
    let release = json!({"op": "release", "lease": got["lease"]});
    assert_eq!(call(&mut lead, &release).await["ok"], json!(true));
    rig.broker.close().await;
}

/// The page is in memory only: a broker started anew knows the row and opens nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_broker_started_anew_opens_no_earlier_page() {
    let mut rig = Rig::new().await;
    let row = rig.attach_page("before").await;
    let mut rig = rig.restart_broker().await;
    let mut lead = rig.agent().await;
    let got = rig.ask(&mut lead, &row).await;
    assert_eq!(got["error"], json!("PageLinkLost"), "{got}");
    assert!(got["next"].is_string(), "{got}");
    assert_eq!(rig.pages().await, json!([]));
    rig.broker.close().await;
}

/// The extension's worker may start anew: tab and document stand. A new browser run ends the link.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_worker_restart_keeps_the_link_and_a_browser_restart_ends_it() {
    let mut rig = Rig::new().await;
    let row = rig.attach_page("before").await;
    rig.reconnect("inc-1").await;
    let mut lead = rig.agent().await;
    let (got, probe) = rig.open(&mut lead, &row).await;
    assert_eq!(got["ok"], json!(true), "{got}");
    assert_eq!(probe["pin"]["document"], json!(DOCUMENT));
    let row = rig.attach_page("again").await;
    rig.reconnect("inc-2").await;
    rig.grant().await;
    let mut lead = rig.agent().await;
    assert_eq!(
        rig.ask(&mut lead, &row).await["error"],
        json!("BrowserRestarted")
    );
    rig.broker.close().await;
}

/// A connection on another profile opens nothing, and says which profile it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_profiles_connection_opens_nothing() {
    let mut rig = Rig::new().await;
    let row = rig.attach_page("mine").await;
    let _other = rig.second_profile().await;
    let mut lead = rig.agent_on(GUEST).await;
    let got = rig.ask(&mut lead, &row).await;
    assert_eq!(got["error"], json!("WrongProfile"), "{got}");
    assert_eq!(got["profile"], json!(OWNER.profile));
    // It bound nothing: the right connection still opens the page.
    let mut lead = rig.agent().await;
    let (got, _) = rig.open(&mut lead, &row).await;
    assert_eq!(got["ok"], json!(true), "{got}");
    rig.broker.close().await;
}

/// A tab another session works in stays its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tab_another_session_holds_is_not_taken() {
    let mut rig = Rig::new().await;
    let row = rig.attach_page("busy").await;
    let mut other = rig.agent().await;
    let held = rig.select(&mut other).await;
    let mut lead = rig.agent().await;
    let got = rig.ask(&mut lead, &row).await;
    assert_eq!(got["error"], json!("TabClaimed"), "{got}");
    assert!(
        got["holder"].is_string() && got["expires_at"].is_number(),
        "{got}"
    );
    assert_eq!(rig.state_of(&row).await, json!(["waiting", "TabClaimed"]));
    let release = json!({"op": "release", "lease": held["lease"]});
    assert_eq!(call(&mut other, &release).await["ok"], json!(true));
    let (got, _) = rig.open(&mut lead, &row).await;
    assert_eq!(got["ok"], json!(true), "{got}");
    rig.broker.close().await;
}

/// Asking for the other kind of lease on a tab this session holds changes neither.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_ordinary_lease_and_a_fixed_one_never_turn_into_each_other() {
    let mut rig = Rig::new().await;
    let row = rig.attach_page("both").await;
    let mut lead = rig.agent().await;
    let plain = rig.select(&mut lead).await;
    let got = rig.ask(&mut lead, &row).await;
    assert_eq!(got["error"], json!("TabClaimed"), "{got}");
    assert!(
        got["next"]
            .as_str()
            .is_some_and(|n| n.contains("browser_release"))
    );
    let release = |lease: &Value| json!({"op": "release", "lease": lease});
    assert_eq!(
        call(&mut lead, &release(&plain["lease"])).await["ok"],
        json!(true)
    );
    let (fixed, _) = rig.open(&mut lead, &row).await;
    let select = json!({"op": "select", "tab": TAB});
    assert_eq!(call(&mut lead, &select).await["error"], json!("TabClaimed"));
    // A later message on the same tab replaces the lease of the earlier one.
    let next = rig.attach_page("second message").await;
    let (second, _) = rig.open(&mut lead, &next).await;
    assert_ne!(second["lease"], fixed["lease"]);
    let old = call(&mut lead, &release(&fixed["lease"])).await;
    assert_eq!(old["error"], json!("StaleLease"), "{old}");
    rig.broker.close().await;
}

/// The strict field check stays: a wrong page sends nothing, and a send without one is as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_send_without_a_page_is_as_before_and_a_wrong_page_is_refused() {
    let mut rig = Rig::new().await;
    rig.send_plain("plain").await;
    let before = rig.rows();
    let good = page_frame();
    let mut extra = good.clone();
    extra["window"] = json!(1);
    let mut short = good.clone();
    short.as_object_mut().expect("page").remove("title");
    for page in [json!(null), json!("x"), extra, short] {
        let frame = json!({"id": "bad", "op": "owner_panel_send", "thread": "t1",
                           "text": "x", "page": page});
        let got = call(&mut rig.port, &frame).await;
        assert_eq!(got["error"], json!("InvalidRequest"), "{got}");
    }
    let frame = json!({"id": "bad", "op": "owner_panel_send", "thread": "t1",
                       "text": "x", "tab": 7});
    assert_eq!(
        call(&mut rig.port, &frame).await["error"],
        json!("InvalidRequest")
    );
    assert_eq!(rig.rows(), before, "nothing was written");
    rig.broker.close().await;
}

/// Every allowed op's request, on `lease`.
fn allowed(lease: &Value) -> Vec<Value> {
    let mut ops = vec![
        json!({"op": "page_read"}),
        json!({"op": "page_find", "role": "button"}),
        json!({"op": "page_timing"}),
        json!({"op": "page_capture_network", "window_ms": 0}),
        json!({"op": "page_console_read", "window_ms": 0}),
        json!({"op": "page_screenshot"}),
        json!({"op": "page_dom"}),
        json!({"op": "page_click", "ref": "1.0"}),
        json!({"op": "page_hover", "ref": "1.0"}),
        json!({"op": "page_type", "ref": "1.0", "text": "x"}),
        json!({"op": "page_replace_text", "ref": "1.0", "find": "a", "replace": "b"}),
        json!({"op": "page_press", "ref": null, "key": "Enter", "modifiers": []}),
        json!({"op": "page_scroll", "to": "down", "ref": null, "wait_ms": 0}),
        json!({"op": "page_select", "ref": "1.0", "value": "x"}),
        json!({"op": "page_drag", "ref": "1.0", "target": "1.1"}),
        json!({"op": "page_upload", "ref": "1.0",
               "files": [{"name": "a.txt", "type": "text/plain", "data": "aGk="}]}),
    ];
    for (i, op) in ops.iter_mut().enumerate() {
        op["lease"] = lease.clone();
        if i > 6 {
            op["request_id"] = json!(format!("r{i}"));
        }
    }
    ops
}

/// Each op on the lease reaches the worker with the page it is fixed to.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_op_on_the_lease_names_its_page_to_the_worker() {
    let mut rig = Rig::new().await;
    let row = rig.attach_page("work on this").await;
    let mut lead = rig.agent().await;
    let (got, _) = rig.open(&mut lead, &row).await;
    for ask in allowed(&got["lease"]) {
        send(&mut lead, &ask).await;
        let cmd = rig.refuse("StaleElement").await;
        assert_eq!(
            cmd["pin"],
            json!({"document": DOCUMENT, "url": URL}),
            "{ask}"
        );
        assert_eq!(cmd["document"], json!(DOCUMENT), "{ask}");
        assert_eq!(
            recv(&mut lead).await["error"],
            json!("StaleElement"),
            "{ask}"
        );
    }
    // An ordinary lease names none.
    let release = json!({"op": "release", "lease": got["lease"]});
    assert_eq!(call(&mut lead, &release).await["ok"], json!(true));
    let plain = rig.select(&mut lead).await;
    send(
        &mut lead,
        &json!({"op": "page_read", "lease": plain["lease"]}),
    )
    .await;
    assert!(rig.refuse("StaleElement").await.get("pin").is_none());
    assert_eq!(recv(&mut lead).await["error"], json!("StaleElement"));
    rig.broker.close().await;
}

/// The page changed: that op and every later one are refused under that name,
/// and only the first asks the worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_changed_page_ends_the_lease_for_every_op() {
    let mut rig = Rig::new().await;
    let mut lead = rig.agent().await;
    let moved = json!({"reason": "page_moved", "site": "inject"});
    for (error, fields) in [("DocumentChanged", json!({})), ("OutcomeUnknown", moved)] {
        let row = rig.attach_page(error).await;
        let (got, _) = rig.open(&mut lead, &row).await;
        let type_ = json!({"op": "page_type", "lease": got["lease"], "ref": "1.0", "text": "x",
                           "request_id": format!("first-{error}")});
        send(&mut lead, &type_).await;
        rig.refuse_with(error, fields).await;
        let first = recv(&mut lead).await;
        assert_eq!(first["error"], json!(error), "{first}");
        for (i, mut ask) in allowed(&got["lease"]).into_iter().enumerate() {
            if ask.get("request_id").is_some() {
                ask["request_id"] = json!(format!("{error}-{i}"));
            }
            let refused = call(&mut lead, &ask).await;
            assert_eq!(
                refused["error"],
                json!("DocumentChanged"),
                "{ask}: {refused}"
            );
            assert!(refused["next"].is_string(), "{refused}");
        }
        // Opening the message again does not follow the page either.
        assert_eq!(
            rig.ask(&mut lead, &row).await["error"],
            json!("DocumentChanged")
        );
        assert_eq!(
            rig.state_of(&row).await,
            json!(["ended", "DocumentChanged"])
        );
        let release = json!({"op": "release", "lease": got["lease"]});
        assert_eq!(call(&mut lead, &release).await["ok"], json!(true));
    }
    rig.broker.close().await;
}

/// A worker that answers for another document is not believed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_of_another_document_is_not_passed_on() {
    let mut rig = Rig::new().await;
    let row = rig.attach_page("read this").await;
    let mut lead = rig.agent().await;
    let (got, _) = rig.open(&mut lead, &row).await;
    send(
        &mut lead,
        &json!({"op": "page_read", "lease": got["lease"]}),
    )
    .await;
    let other = json!({"document": "OTHER", "origin": ORIGIN, "url": URL, "title": "t",
                       "text": "zz-other", "elements": [], "truncated": false});
    rig.answer(&other).await;
    let refused = recv(&mut lead).await;
    assert_eq!(refused["error"], json!("DocumentChanged"), "{refused}");
    assert!(!refused.to_string().contains("zz-other"));
    rig.broker.close().await;
}

/// What leaves the page, or changes more than the page, is refused here by name.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_op_that_leaves_the_page_is_refused_and_keeps_the_lease() {
    let mut rig = Rig::new().await;
    let row = rig.attach_page("stay").await;
    let mut lead = rig.agent().await;
    let (got, _) = rig.open(&mut lead, &row).await;
    let asks = [
        json!({"op": "page_navigate", "url": "https://b.example.test/", "request_id": "n1"}),
        json!({"op": "page_back", "request_id": "n2"}),
        json!({"op": "page_forward", "request_id": "n3"}),
        json!({"op": "page_reload", "request_id": "n4"}),
        json!({"op": "switch"}),
        json!({"op": "page_downloads"}),
        json!({"op": "page_emulate", "javascript": false, "color_scheme": null, "width": 0, "height": 0}),
    ];
    for mut ask in asks {
        ask["lease"] = got["lease"].clone();
        let refused = call(&mut lead, &ask).await;
        assert_eq!(
            refused["error"],
            json!("NotAllowedOnAttachedPage"),
            "{ask}: {refused}"
        );
        assert!(refused["next"].is_string(), "{refused}");
    }
    let mut read = json!({"op": "page_read", "lease": got["lease"]});
    send(&mut lead, &read).await;
    let page = json!({"document": DOCUMENT, "origin": ORIGIN, "url": URL, "title": TITLE,
                      "text": "", "elements": [], "truncated": false});
    let cmd = rig.answer(&page).await;
    assert_eq!(
        cmd["op"],
        json!("page_read"),
        "nothing else reached the worker"
    );
    let seen = recv(&mut lead).await;
    assert_eq!(seen["ok"], json!(true), "{seen}");
    // The audit line of a read on this lease names no site; an ordinary one does.
    assert!(!rig.audit().contains("a.example.test"));
    let release = json!({"op": "release", "lease": got["lease"]});
    assert_eq!(call(&mut lead, &release).await["ok"], json!(true));
    read["lease"] = rig.select(&mut lead).await["lease"].clone();
    send(&mut lead, &read).await;
    rig.answer(&page).await;
    assert_eq!(recv(&mut lead).await["ok"], json!(true));
    assert!(rig.audit().contains("a.example.test"));
    rig.broker.close().await;
}

/// An argument the worker refuses names its cause and what to do.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_op_the_worker_does_not_allow_names_the_next_step() {
    let mut rig = Rig::new().await;
    let row = rig.attach_page("frames").await;
    let mut lead = rig.agent().await;
    let (got, _) = rig.open(&mut lead, &row).await;
    let ask = json!({"op": "page_click", "lease": got["lease"], "ref": "3:1.0", "request_id": "f"});
    send(&mut lead, &ask).await;
    let cause = json!({"cause": "cross_origin_frame"});
    rig.refuse_with("NotAllowedOnAttachedPage", cause).await;
    let refused = recv(&mut lead).await;
    assert_eq!(refused["error"], json!("NotAllowedOnAttachedPage"));
    assert_eq!(refused["cause"], json!("cross_origin_frame"));
    assert!(
        refused["next"]
            .as_str()
            .is_some_and(|n| n.contains("browser_select"))
    );
    assert_eq!(rig.state_of(&row).await[0], json!("opened"));
    rig.broker.close().await;
}

/// The owner's Cancel ends the work and the link; only a new message opens the page again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_after_the_page_was_opened_ends_the_link() {
    let mut rig = Rig::new().await;
    let row = rig.attach_page("stop me").await;
    let mut lead = rig.agent().await;
    let (got, _) = rig.open(&mut lead, &row).await;
    let ask = json!({"op": "page_click", "lease": got["lease"], "ref": "1.0", "request_id": "c"});
    send(&mut lead, &ask).await;
    let how = json!({"reason": "user_cancelled", "site": "cancel"});
    rig.refuse_with("OutcomeUnknown", how).await;
    let first = recv(&mut lead).await;
    assert_eq!(first["reason"], json!("user_cancelled"), "{first}");
    let read = json!({"op": "page_read", "lease": got["lease"]});
    assert_eq!(
        call(&mut lead, &read).await["error"],
        json!("UserCancelled")
    );
    assert_eq!(
        rig.ask(&mut lead, &row).await["error"],
        json!("UserCancelled")
    );
    assert_eq!(rig.state_of(&row).await, json!(["ended", "UserCancelled"]));
    rig.broker.close().await;
}

/// The caller check on real processes: the MCP server a process called `claude`
/// with the configured name started opens the page, and any other one does not.
#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_mcp_server_of_the_named_session_opens_the_page() {
    let mut rig = Rig::live().await;
    let row = rig.attach_page("real").await;
    let refused = mcp_opens(&mut rig, "synthetic-worker", &row, false).await;
    assert!(refused.contains("NotArchitect"), "{refused}");
    let opened = mcp_opens(&mut rig, LEAD, &row, true).await;
    assert!(opened.contains("untrusted_page_output"), "{opened}");
    rig.broker.close().await;
}

/// Only macOS reads a process's parent and arguments: elsewhere the named session is refused too.
#[cfg(not(target_os = "macos"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_named_session_is_refused_where_processes_are_not_read() {
    let mut rig = Rig::live().await;
    let row = rig.attach_page("real").await;
    let refused = mcp_opens(&mut rig, LEAD, &row, false).await;
    assert!(refused.contains("NotArchitect"), "{refused}");
    rig.broker.close().await;
}
