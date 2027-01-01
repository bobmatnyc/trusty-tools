//! #14815: when a page may go to a second session, and how the receiver's lease ends.

use serde_json::{Value, json};

use crate::dom::page;
use crate::env::*;
use crate::handoff::{Case, HELPER, accept, page_read, read};

/// What phase 1's panel showed: the Architect alone.
const OLD_TOLD: &str = "This gives the Architect access to this page only, for 30 minutes at most and not after it changes. Its other browser access stays as it is.";

/// The receiver's read of the page, answered by the browser.
async fn works(case: &mut Case, lease: &Value) {
    send(&mut case.helper, &read(lease)).await;
    case.rig.answer(&page_read()).await;
    let got = recv(&mut case.helper).await;
    assert_eq!(got["ok"], json!(true), "{got}");
}

async fn taken(case: &mut Case) -> Value {
    let code = case.code().await;
    let (got, _) = case.accept(&code).await;
    assert_eq!(got["ok"], json!(true), "{got}");
    got["lease"].clone()
}

/// An older panel, and one with other words, sent the page: the Architect has it, and only he.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_page_sent_without_the_sentence_is_not_handed_over() {
    let mut case = Case::new().await;
    // The sentence without the frames, and the one of page_dom alone.
    let no_frames = TOLD.replace(
        "content, field values such as passwords and the frames Trusty Browser can read included",
        "content and field values such as passwords included",
    );
    let alone = TOLD
        .replace(
            "Architect, and one session it names, access",
            "Architect access",
        )
        .replace("Their other", "Its other");
    assert!(no_frames != TOLD && alone != TOLD);
    let older = [
        None,
        Some(""),
        Some(OLD_TOLD),
        Some(no_frames.as_str()),
        Some(alone.as_str()),
    ];
    for told in older {
        case.rig.caller(LEAD);
        case.row = case.rig.attach_told("older panel", told).await;
        let (got, _) = case.rig.open(&mut case.lead, &case.row).await;
        assert_eq!(got["ok"], json!(true), "{told:?}: {got}");
        case.lease = got["lease"].clone();
        let refused = case.offer(HELPER).await;
        assert_eq!(
            refused["error"],
            json!("HandoffNotShown"),
            "{told:?}: {refused}"
        );
        assert!(refused.get("code").is_none(), "{refused}");
        let next = refused["next"].as_str().unwrap_or("");
        assert!(
            next.contains("reload the Trusty Browser extension"),
            "{next}"
        );
        // The Architect reads on, the whole DOM too.
        case.assert_lead_holds().await;
        let dom = json!({"op": "page_dom", "lease": case.lease});
        send(&mut case.lead, &dom).await;
        case.rig.answer(&page(0)).await;
        assert_eq!(recv(&mut case.lead).await["ok"], json!(true));
    }
    let line = r#""op":"handoff","outcome":"HandoffNotShown""#;
    assert_eq!(case.rig.audit().matches(line).count(), 5);
    // With the sentence the same page goes.
    let row = case.rig.attach_told("new panel", Some(TOLD)).await;
    case.rig.caller(LEAD);
    let (got, _) = case.rig.open(&mut case.lead, &row).await;
    case.lease = got["lease"].clone();
    taken(&mut case).await;
    case.rig.broker.close().await;
}

/// Only the wall clock moves, as while the Mac sleeps: five minutes end the lease for good.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sleep_counts_as_idle_time_and_a_clock_set_back_ends_the_lease() {
    // (what, seconds the clock moves, whether it is set right again)
    for (what, moved, back) in [
        ("five minutes", 300.0, false),
        ("a long sleep", 900.0, false),
        ("a long sleep and a clock set back", 900.0, true),
        ("a clock set back", -60.0, false),
        ("a clock set back and forth", -60.0, true),
    ] {
        let mut case = Case::new().await;
        case.rig.pass(100.0);
        let lease = taken(&mut case).await;
        case.rig.pass(299.0);
        works(&mut case, &lease).await; // Each use starts the time anew.
        case.rig.pass(299.0);
        works(&mut case, &lease).await;
        case.rig.pass(moved);
        for _ in 0..2 {
            let late = call(&mut case.helper, &read(&lease)).await;
            assert_eq!(late["error"], json!("HandoffIdle"), "{what}: {late}");
            assert!(late["next"].is_string(), "{late}");
            if back {
                case.rig.pass(-moved);
            }
        }
        let state = case.rig.state_of(&case.row).await;
        assert_eq!(state, json!(["ended", "HandoffIdle"]), "{what}");
        // The tab is free at once, and nobody gets the page back.
        let plain = case.rig.select(&mut case.lead).await;
        assert!(plain["lease"].is_string(), "{plain}");
        case.rig.caller(LEAD);
        let again = case.rig.ask(&mut case.lead, &case.row).await;
        assert_eq!(again["error"], json!("HandoffIdle"), "{what}: {again}");
        case.rig.broker.close().await;
    }
}

/// Nobody asks the receiver's lease anything: the panel and another session see the end all the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_idle_end_is_seen_without_a_call_of_the_receiver() {
    let mut case = Case::new().await;
    taken(&mut case).await;
    case.rig.pass(300.0);
    case.rig.select(&mut case.lead).await;
    let state = case.rig.state_of(&case.row).await;
    assert_eq!(state, json!(["ended", "HandoffIdle"]));
    case.rig.broker.close().await;
}

/// The clock passes five minutes while the browser answers: the answer comes, the lease does not come back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_use_that_ends_too_late_does_not_revive_the_lease() {
    let mut case = Case::new().await;
    let lease = taken(&mut case).await;
    send(&mut case.helper, &read(&lease)).await;
    let cmd = recv(&mut case.rig.port).await;
    case.rig.pass(301.0);
    let reply = json!({"id": cmd["id"], "ok": true, "email": cmd["email"],
                       "result": page_read(), "tab": cmd["tab"]});
    send(&mut case.rig.port, &reply).await;
    recv(&mut case.helper).await;
    let late = call(&mut case.helper, &read(&lease)).await;
    assert_eq!(late["error"], json!("HandoffIdle"), "{late}");
    case.rig.broker.close().await;
}

/// The accept ends what `page_dom` holds for the giver; a refused one ends nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_givers_held_read_ends_at_the_handoff() {
    let mut case = Case::new().await;
    let code = case.code().await;
    send(&mut case.helper, &accept(&code)).await;
    case.rig.refuse("PermissionNeeded").await;
    let (refused, stopped) = case.rig.settled(&mut case.helper).await;
    assert_eq!(refused["error"], json!("PermissionNeeded"), "{refused}");
    assert!(!stopped, "the giver still has its page");
    let (got, _) = case.accept(&code).await;
    assert_eq!(got["ok"], json!(true), "{got}");
    assert!(case.stopped, "the browser was not told to drop the read");
    case.rig.broker.close().await;
}

/// "Done" is said of a release alone; each other end has its own name or a neutral one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_panel_hears_why_the_receiver_lost_the_page() {
    for want in ["HandoffReleased", "HandoffEnded", "BrowserRestarted"] {
        let mut case = Case::new().await;
        let lease = taken(&mut case).await;
        match want {
            "HandoffReleased" => {
                let release = json!({"op": "release", "lease": lease});
                let got = call(&mut case.helper, &release).await;
                assert_eq!(got["ok"], json!(true), "{got}");
            }
            // The link to the browser was lost; the browser itself ran on.
            "HandoffEnded" => case.rig.reconnect("inc-1").await,
            _ => {
                case.rig.reconnect("inc-2").await;
                let gone = recv(&mut case.rig.port).await;
                assert_eq!(gone["op"], json!("grant_end"), "{gone}");
            }
        }
        let state = case.rig.state_of(&case.row).await;
        assert_eq!(state, json!(["ended", want]));
        // The first reason stays.
        case.rig.pass(600.0);
        let state = case.rig.state_of(&case.row).await;
        assert_eq!(state, json!(["ended", want]));
        case.rig.broker.close().await;
    }
}

/// A receiver that left is not called idle because the owner looked at the panel late.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_receiver_that_left_is_not_called_idle() {
    let mut case = Case::new().await;
    taken(&mut case).await;
    case.helper = case.rig.agent().await; // The old connection closes.
    case.detached(1).await;
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    case.rig.pass(600.0);
    let state = case.rig.state_of(&case.row).await;
    assert_eq!(state, json!(["ended", "HandoffEnded"]));
    case.rig.broker.close().await;
}
